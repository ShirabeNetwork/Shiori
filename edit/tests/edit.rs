use shiori_edit::{Editor, SaveOptions, Segment};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use tempfile::tempdir;

#[test]
fn original_coordinates_and_all_edited_slices() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let dest = dir.path().join("output");
    let original = b"0123456789";
    fs::write(&path, original)?;
    let mut ed = Editor::open(&path)?;
    ed.delete(8..9)?;
    ed.insert(10, "end")?;
    ed.splice(4..7, 2..6)?;
    ed.replace(1..3, "hello")?;
    ed.insert(1, "A")?;
    ed.insert(1, "B")?;
    let plan = ed.plan()?;
    let expected = b"0ABhello3234579end";
    assert_eq!(plan.len() as usize, expected.len());
    let mut delta = Vec::new();
    for (out, segment) in plan.segments() {
        assert_eq!(delta.len() as u64, out.start);
        delta.extend_from_slice(match segment {
            Segment::Text(s) => s,
            Segment::Copy(r) => &original[r.start as usize..r.end as usize],
        });
    }
    assert_eq!(delta, expected);
    for a in 0..=plan.len() {
        for b in a..=plan.len() {
            let mut out = vec![];
            plan.write_slice(a..b, &mut out)?;
            assert_eq!(out, &expected[a as usize..b as usize]);
            let mut via_plan = vec![];
            plan.slice(a..b)?.write_to(&mut via_plan)?;
            assert_eq!(via_plan, out);
        }
    }
    for clone_unchanged in [false, true] {
        for block_bytes in [1, 3, 5, 16, 512] {
            let stats = plan.save(
                &dest,
                SaveOptions {
                    block_bytes,
                    clone_unchanged,
                    sync_file: true,
                },
            )?;
            assert_eq!(fs::read(&dest)?, expected);
            assert_eq!(stats.output_bytes, plan.len());
            if !stats.cloned {
                assert_eq!(stats.written_bytes, plan.len());
                assert_eq!(stats.tasks, plan.len().div_ceil(block_bytes as u64));
            }
        }
    }
    assert_eq!(fs::read(path)?, original);
    Ok(())
}

#[test]
fn shifted_regions_end_when_offsets_align_again() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("in");
    fs::write(&path, b"0123456789")?;
    let mut ed = Editor::open(&path)?;
    ed.insert(2, "ab")?;
    ed.delete(5..7)?;
    ed.replace(8..9, "c")?;
    let p = ed.plan()?;
    let stats = p.save(&path, SaveOptions::default())?;
    assert_eq!(fs::read(&path)?, b"01ab2347c9");
    assert_eq!(stats.written_bytes, if stats.cloned { 6 } else { 10 });
    assert!(p.save(&path, SaveOptions::default()).is_err());
    Ok(())
}

#[test]
fn reject_overlap_bad_ranges_and_stale_sources() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("in");
    fs::write(&path, "x = 17")?;
    let mut ed = Editor::open(&path)?;
    assert!(ed.read_at(u64::MAX, &mut [0]).is_err());
    assert!(ed.splice(2..3, 4..7).is_err());
    assert!(ed.insert(7, "0").is_err());
    ed.replace(2..5, "")?;
    ed.insert(3, "0")?;
    assert!(ed.plan().is_err());
    ed.clear();
    let p = ed.plan()?;
    assert!(p.read_at(6, &mut [0]).is_err());
    assert!(
        p.save(
            &path,
            SaveOptions {
                block_bytes: 0,
                ..Default::default()
            }
        )
        .is_err()
    );
    fs::write(&path, "x = 555")?;
    assert!(p.save(&path, SaveOptions::default()).is_err());
    assert_eq!(fs::read(&path)?, b"x = 555");
    Ok(())
}

#[test]
fn slices_past_four_gib_use_64_bit_offsets() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("sparse");
    let n = (1_u64 << 32) + 99;
    let mut file = File::create(&path)?;
    file.seek(SeekFrom::Start(n))?;
    file.write_all(b"end")?;
    drop(file);
    let mut ed = Editor::open(&path)?;
    ed.insert(0, "plus")?;
    ed.splice(n..n, n..n + 3)?;
    let mut buf = [0; 6];
    ed.plan()?.read_at(n + 4, &mut buf)?;
    assert_eq!(&buf, b"endend");
    Ok(())
}

#[test]
fn empty_and_truncated_files() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("empty");
    fs::write(&path, "")?;
    let mut ed = Editor::open(&path)?;
    assert!(ed.plan()?.is_empty());
    ed.insert(0, "a=1\n")?;
    ed.plan()?.save(&path, SaveOptions::default())?;
    let mut ed = Editor::open(&path)?;
    ed.delete(0..4)?;
    assert_eq!(ed.plan()?.save(&path, SaveOptions::default())?.tasks, 0);
    assert_eq!(fs::metadata(&path)?.len(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn destination_permissions_and_symlinks() -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempdir()?;
    let src = dir.path().join("input");
    let dest = dir.path().join("output");
    let link = dir.path().join("link");
    fs::write(&src, "original")?;
    fs::write(&dest, "other")?;
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o640))?;
    symlink(&dest, &link)?;
    let ed = Editor::open(&src)?;
    assert!(ed.plan()?.save(&link, SaveOptions::default()).is_err());
    assert_eq!(fs::read(&dest)?, b"other");
    ed.plan()?.save(&dest, SaveOptions::default())?;
    assert_eq!(fs::metadata(&dest)?.permissions().mode() & 0o777, 0o640);
    Ok(())
}

#[test]
fn parallel_subplan_can_cut_within_utf8_and_cross_many_blocks() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let dest = dir.path().join("output");
    let source = b"abc".repeat(300_000);
    fs::write(&path, &source)?;
    let mut ed = Editor::open(&path)?;
    ed.replace(2..7, "🦀")?;
    ed.insert(100_000, "new")?;
    let plan = ed.plan()?.slice(3..800_000)?;
    let mut expected = source;
    expected.splice(100_000..100_000, b"new".iter().copied());
    expected.splice(2..7, "🦀".bytes());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let stats = pool.install(|| {
        plan.save(
            &dest,
            SaveOptions {
                clone_unchanged: false,
                block_bytes: 16384,
                sync_file: false,
            },
        )
    })?;
    assert!(stats.tasks > 40);
    assert_eq!(fs::read(dest)?, expected[3..800_000]);
    Ok(())
}
