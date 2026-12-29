use shiori_edit::{Document, Editor, FULL, ReadAt, STREAM, SaveOptions};
use std::fs;
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counted<'a> {
    input: &'a [u8],
    bytes: AtomicUsize,
    largest: AtomicUsize,
}

impl<'a> Counted<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            bytes: 0.into(),
            largest: 0.into(),
        }
    }
}

impl ReadAt for Counted<'_> {
    fn source_len(&self) -> u64 {
        self.input.len() as u64
    }

    fn read_exact_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        self.bytes.fetch_add(buf.len(), Ordering::Relaxed);
        self.largest.fetch_max(buf.len(), Ordering::Relaxed);
        self.input.read_exact_at(at, buf)
    }
}

#[test]
fn both_loaders_support_slices_atomic_saves_and_stale_input_detection() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input");
    let out = dir.path().join("out");
    let source = "[a]\r\ns = 'old' # note\r\n";
    for mode in [STREAM, FULL] {
        fs::write(&path, source)?;
        let mut ed = Editor::open_with_mode(&path, mode)?;
        assert_eq!(ed.as_bytes(), (mode == FULL).then_some(source.as_bytes()));
        assert!(Editor::open(&path)?.as_bytes().is_none());
        ed.batch(|b| b.section("a").key("s").value::<String>("longer"))?;
        let plan = ed.plan()?;
        plan.slice(5..plan.len())?
            .save(&out, SaveOptions::default())?;
        assert_eq!(fs::read_to_string(&out)?, "s = 'longer' # note\r\n");
        fs::write(&path, "replaced = true")?;
        assert!(plan.save(&out, SaveOptions::default()).is_err());
        assert_eq!(fs::read_to_string(&out)?, "s = 'longer' # note\r\n");
        fs::write(&path, "")?;
        let empty = Editor::open_with_mode(&path, mode)?;
        assert_eq!(empty.reader().read(&mut [0; 4])?, 0);
    }
    Ok(())
}

#[test]
fn stream_is_bounded_and_reuses_marks_for_new_ordinals() -> io::Result<()> {
    let row = "[[r]]\nx = 1234\n";
    let text = row.repeat(150_000);
    let mut ed = Editor::from_source(Counted::new(text.as_bytes()));
    for i in [3usize, 149_999, 64_189, 0] {
        ed.clear();
        ed.batch(|b| b.section("r").at(i).key("x").value::<i32>(42))?;
        let read = ed.source().bytes.swap(0, Ordering::Relaxed);
        if i == 3 {
            assert!(read >= text.len() && read < text.len() + 64 * 1024);
        } else {
            assert!(read < 4096, "repeated lookup read {read} bytes");
        }
        let mut sample = [0; 2];
        ed.plan()?.read_at(
            (i * row.len() + row.find("1234").unwrap()) as u64,
            &mut sample,
        )?;
        assert_eq!(&sample, b"42");
    }
    assert!(ed.source().largest.load(Ordering::Relaxed) < 800 * 1024);
    Ok(())
}

#[test]
fn cached_document_tracks_shifted_headers_and_discards_external_changes() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("data");
    let rows = 60_000;
    for mode in [STREAM, FULL] {
        let mut expected = "[[r]]\nx = 'original'\n".repeat(rows);
        fs::write(&path, &expected)?;
        let mut doc = Document::open(&path)?.with_mode(mode);
        for round in 0..10 {
            if round == 5 {
                // A different inode with the same length and shifted headers.
                let alternate = dir.path().join("alternate");
                expected = expected.replacen("x = ", "x=", 1);
                expected.insert_str(0, "\n\n");
                fs::write(&alternate, &expected)?;
                fs::rename(alternate, &path)?;
            }
            let a = (round * 16807 + 13) % (rows / 2);
            let b = rows - 1 - a;
            let value = format!("{} ' \" [[r]]\n", "z".repeat(round * 5));
            let apply = |batch: &mut shiori_edit::Batch| {
                batch.section("r").at(b).key("x").value::<String>(&value);
                batch.section("r").at(a).key("x").value::<String>("a");
            };
            // A fresh planner on every iteration is the independent offset reference.
            let mut reference = Editor::from_source(expected.as_bytes());
            reference.batch(apply)?;
            let mut next = Vec::new();
            reference.plan()?.write_to(&mut next)?;
            doc.batch_write(apply)?;
            assert!(fs::read(&path)? == next, "wrong offsets in round {round}");
            expected = String::from_utf8(next).unwrap();
        }
        doc.batch_write(|b| b.section("r").at(1).key("extra").value::<i32>(1))?;
        doc.batch_write(|b| b.section("r").at(rows - 1).key("x").value::<i32>(123))?;
        assert!(fs::read_to_string(&path)?.ends_with("x = 123\n"));
    }
    Ok(())
}

#[test]
fn readers_return_original_bytes_and_check_the_snapshot_at_both_ends() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input");
    let text = "[[r]]\nx = 1\n".repeat(20_000);
    for mode in [STREAM, FULL] {
        fs::write(&path, &text)?;
        let mut ed = Editor::open_with_mode(&path, mode)?;
        ed.replace(0..5, "# staged")?;
        let mut copy = String::new();
        assert_eq!(ed.reader().read_to_string(&mut copy)?, text.len());
        assert!(copy == text);

        // Two readers keep independent positions.
        let (mut a, mut b) = (ed.reader(), ed.reader());
        let (mut x, mut y) = ([0; 7], [0; 3]);
        assert_eq!((a.read(&mut x)?, b.read(&mut y)?), (7, 3));
        assert_eq!((&x, &y), (b"[[r]]\nx", b"[[r"));

        fs::write(&path, "changed = true")?;
        assert!(ed.reader().read(&mut x).is_err());
        let mut rest = Vec::new();
        assert!(a.read_to_end(&mut rest).is_err());
    }

    let ed = Editor::from_source(Counted::new(text.as_bytes()));
    let mut buf = vec![0; text.len() + 10];
    assert_eq!(ed.reader().read(&mut buf)?, text.len());
    assert_eq!(ed.source().largest.load(Ordering::Relaxed), text.len());
    Ok(())
}
