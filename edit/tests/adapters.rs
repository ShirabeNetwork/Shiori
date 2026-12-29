use shiori_edit::{Editor, ReadAt, WriteAt};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Snapshot<'a> {
    bytes: &'a [u8],
    read: AtomicUsize,
    stale: AtomicBool,
}

impl ReadAt for Snapshot<'_> {
    fn source_len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read.fetch_add(buf.len(), Ordering::Relaxed);
        self.bytes.read_exact_at(offset, buf)
    }

    fn unchanged(&self) -> io::Result<()> {
        if self.stale.load(Ordering::Relaxed) {
            return Err(io::Error::other("stale snapshot"));
        }
        Ok(())
    }
}

struct Sink(Mutex<Vec<u8>>);

impl WriteAt for Sink {
    fn write_all_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let start = offset as usize;
        self.0.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn plans_are_lazy_and_source_checks_survive_slicing() -> io::Result<()> {
    let mut ed = Editor::from_source(Snapshot {
        bytes: b"0123456789",
        read: AtomicUsize::new(0),
        stale: AtomicBool::new(false),
    });
    ed.splice(6..8, 0..3)?;
    ed.replace(2..4, "abcd")?;
    let plan = ed.plan()?.slice(4..11)?;
    assert_eq!(ed.source().read.load(Ordering::Relaxed), 0);
    let dst = Sink(Mutex::new(vec![0; 7]));
    let stats = plan.write_parallel(&dst, 2)?;
    assert_eq!((stats.written_bytes, stats.tasks), (7, 4));
    assert_eq!(*dst.0.lock().unwrap(), b"cd45012");
    assert_eq!(ed.source().read.load(Ordering::Relaxed), 5);
    ed.source().stale.store(true, Ordering::Relaxed);
    assert!(plan.write_parallel(&dst, 2).is_err());
    assert!(plan.write_into(&mut [0; 7], 2).is_err());
    assert!(ed.plan().is_err());
    Ok(())
}

#[test]
fn delta_skips_only_copies_at_unchanged_offsets() -> io::Result<()> {
    let original = b"0123456789";
    let mut ed = Editor::from_source(original.as_slice());
    ed.insert(2, "XY")?;
    ed.delete(4..6)?;
    ed.replace(8..9, "a")?;
    let plan = ed.plan()?;
    let dst = Sink(Mutex::new(original.to_vec()));
    let stats = plan.write_delta(&dst, 3)?;
    assert_eq!((stats.written_bytes, stats.tasks), (5, 3));
    assert!(!stats.cloned);
    assert_eq!(*dst.0.lock().unwrap(), b"01XY2367a9");
    let mut bytes = vec![0; original.len()];
    plan.write_into(&mut bytes, 1)?;
    assert_eq!(bytes, *dst.0.lock().unwrap());
    assert!(plan.write_into(&mut bytes[..9], 1).is_err());
    assert!(plan.write_into(&mut bytes, 0).is_err());
    assert!(plan.write_parallel(&dst, 64 * 1024 * 1024 + 1).is_err());
    let mut file = tempfile::tempfile()?;
    file.set_len(plan.len())?;
    plan.write_parallel(&file, 2)?;
    let mut actual = vec![];
    io::Seek::rewind(&mut file)?;
    io::Read::read_to_end(&mut file, &mut actual)?;
    assert_eq!(actual, bytes);
    Ok(())
}

#[test]
fn memory_batch_ignores_fake_headers_and_preserves_every_other_byte() -> io::Result<()> {
    let prefix = "note = \"\"\"\n[[record]]\nname = 'bad'\n\"\"\"\n";
    let row = "[[record]]\nname = 'old'\n";
    let original = format!("{prefix}{}", row.repeat(60_000));
    let mut editor = Editor::from_source(original.as_bytes());
    editor.batch(|batch| {
        batch
            .section("record")
            .at(49_999)
            .key("name")
            .value::<String>("new");
        batch
            .section("record")
            .at(0)
            .key("name")
            .value::<String>("first");
    })?;
    let expected = format!(
        "{prefix}{}{}{}{}",
        row.replace("old", "first"),
        row.repeat(49_998),
        row.replace("old", "new"),
        row.repeat(10_000)
    );
    let mut out = vec![0; expected.len()];
    editor.plan()?.write_into(&mut out, 8192)?;
    assert!(out == expected.as_bytes());
    Ok(())
}

#[test]
fn empty_plans_and_failed_writes_do_not_report_successful_output() -> io::Result<()> {
    struct Fail;
    impl WriteAt for Fail {
        fn write_all_at(&self, _: u64, _: &[u8]) -> io::Result<()> {
            Err(io::Error::other("failed write"))
        }
    }
    let mut ed = Editor::from_source(b"".as_slice());
    ed.plan()?.write_into(&mut [], 1)?;
    assert_eq!(ed.plan()?.write_parallel(&Fail, 1)?.tasks, 0);
    assert!(ed.read_at(u64::MAX, &mut []).is_err());
    ed.insert(0, "x = 0\n")?;
    assert!(ed.plan()?.write_parallel(&Fail, 1).is_err());
    assert!(ed.plan()?.write_delta(&Fail, 1).is_err());
    Ok(())
}
