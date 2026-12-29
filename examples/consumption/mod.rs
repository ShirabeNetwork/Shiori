//! All modes decode the same schema and count active records tagged "team".
//! Compare the row API against the original Vec loop, a hand-written
//! reduction over worker-owned chunks, and toml-spanner with per-block arenas.
use super::{Record, Rows, VecDoc, spanner};
use rayon::prelude::*;
use serde::Deserialize;
use shiori_edit::Editor;
use shiori_parse::{Chunks, Datetime, Parser, TomlDecode};
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};

const WINDOW: usize = 8 * 1024 * 1024;

#[derive(Deserialize, TomlDecode)]
struct ChunkRows<'a> {
    #[serde(borrow)]
    #[parallel(rows)]
    record: Chunks<Record<'a>>,
}

fn selected(row: &Record<'_>) -> bool {
    row.active && row.tags[0] == "team"
}

// Exercise the real typed terminals outside all timed processes. A matching
// count alone would miss duplicated, dropped or incorrectly decoded records.
pub fn verify(path: &str, bytes: &[u8], parser: Parser, expected: &VecDoc<'_>, stream: bool) {
    #[derive(Deserialize)]
    struct Header {
        title: String,
        owner: Owner,
    }

    #[derive(Deserialize)]
    struct Owner {
        name: String,
        created: Datetime,
    }

    macro_rules! check {
        ($source:expr) => {{
            let (header, rows) = $source.metadata::<Header>().unwrap();
            assert_eq!(header.title, expected.title);
            assert_eq!(header.owner.name, expected.owner.name);
            assert_eq!(header.owner.created, expected.owner.created);
            let mut reference = expected.record.iter();
            rows.for_each_ordered(|_, row| assert_eq!(Some(&row), reference.next()))
                .unwrap();
            assert!(reference.next().is_none());
            let seen: Vec<_> = (0..expected.record.len())
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect();
            $source
                .par_for_each(|_, row| {
                    let i = usize::try_from(row.id - 1).unwrap();
                    assert_eq!(row, expected.record[i]);
                    assert!(!seen[i].swap(true, Ordering::Relaxed));
                })
                .unwrap();
            assert!(seen.into_iter().all(|flag| flag.into_inner()));
        }};
    }
    check!(parser.rows::<Record>("record", bytes));
    if stream {
        let input = Editor::open(path).unwrap();
        check!(
            parser
                .stream::<Record>("record", input.reader())
                .batch_bytes(WINDOW)
        );
    }
}

// The two sources have distinct row lifetimes. Share the actual consumer
// expressions so the file and memory benchmarks do exactly the same work.
macro_rules! consume {
    ($source:expr, $method:expr) => {{
        let rows = $source.filter(selected);
        match $method {
            "ordered" => {
                let mut total = 0;
                rows.for_each_ordered(|_, _| total += 1).unwrap();
                total
            }
            "par" => {
                let total = AtomicUsize::new(0);
                rows.par_for_each(|_, _| {
                    total.fetch_add(1, Ordering::Relaxed);
                })
                .unwrap();
                total.into_inner()
            }
            "fold" => rows
                .fold(|| 0usize, |total, _, _| *total += 1)
                .reduce(|a, b| a + b)
                .unwrap(),
            "count" => rows.count().unwrap() as usize,
            method => panic!("unknown row benchmark: {method}"),
        }
    }};
}

pub fn memory(bytes: &[u8], method: &str, parser: Parser, block: usize) -> usize {
    match method {
        "vec" => {
            let (doc, _) = parser.parse_slice::<Rows>(bytes).unwrap();
            let mut total = 0;
            for row in doc.record {
                total += usize::from(selected(&row));
            }
            total
        }
        "chunks" => {
            let (doc, _) = parser.parse_slice::<ChunkRows>(bytes).unwrap();
            doc.record
                .as_chunks()
                .par_iter()
                .map(|part| part.iter().filter(|r| selected(r)).count())
                .sum()
        }
        "spanner" => spanner::count_active_team(bytes, block),
        _ => consume!(parser.rows::<Record>("record", bytes), method),
    }
}

pub fn stream(path: &str, method: &str, parser: Parser, block: usize) -> usize {
    if method == "vec" {
        // Preserve the exact reader used by the original README example.
        let mut total = 0;
        shiori_edit_v1::Editor::open(path)
            .unwrap()
            .for_each_row_batch("record", WINDOW, |_, bytes| {
                total += memory(bytes, method, parser, block);
                Ok(())
            })
            .unwrap();
        return total;
    }
    let input = Editor::open(path).unwrap();
    if matches!(method, "chunks" | "spanner") {
        return fixture_windows(input.reader(), |bytes| memory(bytes, method, parser, block));
    }
    consume!(
        parser
            .stream::<Record>("record", input.reader())
            .batch_bytes(WINDOW),
        method
    )
}

// Both hand-tuned baselines can split the dense fixture on a literal LF
// header. Never use this shortcut for general TOML with multiline strings.
fn fixture_windows(mut reader: impl Read, count: impl Fn(&[u8]) -> usize) -> usize {
    let mut buffer = vec![0; WINDOW];
    let mut held = 0;
    let mut total = 0;
    loop {
        while held < WINDOW {
            match reader.read(&mut buffer[held..]).unwrap() {
                0 => return total + if held == 0 { 0 } else { count(&buffer[..held]) },
                n => held += n,
            }
        }
        let take = memchr::memmem::rfind(&buffer, b"\n[[record]]\n").unwrap() + 1;
        total += count(&buffer[..take]);
        buffer.copy_within(take..held, 0);
        held -= take;
    }
}
