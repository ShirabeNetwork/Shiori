//! Run on SampleTestFiles' named TOML fixtures. File I/O is outside the timer.
mod spanner;
mod support;
use cpu_time::ProcessTime;
use par_toml::{Chunks, Datetime, Parser, Stats, TomlDecode, TomlRow};
use rayon::ThreadPoolBuilder;
use serde::Deserialize;
use std::{env, fs, hint::black_box, time::Instant};

#[derive(Debug, Deserialize, PartialEq)]
struct Owner<'a> {
    name: &'a str,
    created: Datetime,
}

#[derive(Debug, Deserialize, PartialEq, TomlRow)]
struct Record<'a> {
    id: u64,
    name: &'a str,
    email: &'a str,
    active: bool,
    balance: f64,
    signup_date: Datetime,
    #[serde(borrow)]
    tags: [&'a str; 2],
}

macro_rules! document {
    ($name:ident, $storage:ident, $mode:ident) => {
        #[derive(Debug, Deserialize, TomlDecode)]
        struct $name<'a> {
            title: &'a str,
            #[serde(borrow)]
            owner: Owner<'a>,
            #[serde(borrow)]
            #[parallel($mode)]
            record: $storage<Record<'a>>,
        }
    };
}

document!(BatchDoc, Chunks, rows);
document!(VecDoc, Vec, rows);
document!(SerdeDoc, Chunks, serde_rows);

// A smaller untimed oracle for machines unable to hold the full toml
// parse. Only valid on the generated fixture with unambiguous LF headers.
// The candidates still receive the complete, unchanged input.
fn windowed_reference(bytes: &[u8]) -> VecDoc<'_> {
    #[derive(Deserialize)]
    struct Rows<'a> {
        #[serde(borrow)]
        record: Vec<Record<'a>>,
    }

    const WINDOW: usize = 4 * 1024 * 1024;
    let marker = memchr::memmem::Finder::new(b"\n[[record]]\n");
    let next = |start: usize| {
        let from = start.saturating_add(WINDOW);
        bytes
            .get(from..)
            .and_then(|b| marker.find(b))
            .map_or(bytes.len(), |at| from + at + 1)
    };
    let mut start = next(0);
    let mut doc: VecDoc = toml::from_slice(&bytes[..start]).unwrap();
    while start < bytes.len() {
        let end = next(start);
        let rows: Rows = toml::from_slice(&bytes[start..end]).unwrap();
        doc.record.extend(rows.record);
        start = end;
    }
    doc
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let path = args
        .first()
        .expect("FILE [chunks|vec|serde|whole|table|spanner|spanner-split|spanner-dom|verify|verify-windowed] [threads] [iterations] [block KiB]");
    let mode = args.get(1).map(String::as_str).unwrap_or("chunks");
    let num = |i, default: usize| {
        args.get(i)
            .map(|s: &String| s.parse().unwrap())
            .unwrap_or(default)
    };
    let threads = num(2, 0);
    let rounds = num(3, 7).max(1);
    let kib = num(4, 256);
    let bytes = fs::read(path).unwrap();
    support::lock_buffers(bytes.len());
    let parser = Parser::default().block_bytes(kib * 1024);
    let pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    if matches!(mode, "verify" | "verify-windowed") {
        let (reference, oracle): (VecDoc, _) = if mode == "verify" {
            (toml::from_slice(&bytes).unwrap(), "full")
        } else {
            (windowed_reference(&bytes), "windowed")
        };
        pool.install(|| spanner::verify(&bytes, &reference, kib * 1024));
        let (actual, stats) = pool
            .install(|| parser.parse_slice::<BatchDoc>(&bytes))
            .unwrap();
        assert_eq!(actual.title, reference.title);
        assert_eq!(actual.owner, reference.owner);
        assert!(actual.record.iter().eq(&reference.record));
        let (flat, _) = pool
            .install(|| parser.parse_slice::<VecDoc>(&bytes))
            .unwrap();
        assert_eq!(flat.title, reference.title);
        assert_eq!(flat.owner, reference.owner);
        assert!(flat.record == reference.record);
        drop(flat);
        let (serde, _) = pool
            .install(|| parser.parse_slice::<SerdeDoc>(&bytes))
            .unwrap();
        assert_eq!(serde.title, reference.title);
        assert_eq!(serde.owner, reference.owner);
        assert!(serde.record.iter().eq(&reference.record));
        println!(
            "{} records match the {oracle} typed parse (chunks, vec, serde, toml-spanner whole and split), {:?}",
            reference.record.len(),
            stats
        );
        return;
    }
    let run = || -> (usize, Option<Stats>) {
        macro_rules! measure {
            ($t:ty) => {{
                let (doc, stats) = parser.parse_slice::<$t>(black_box(&bytes)).unwrap();
                black_box((&doc.title, &doc.owner));
                (black_box(doc).record.len(), Some(stats))
            }};
        }
        match mode {
            "chunks" => measure!(BatchDoc),
            "vec" => measure!(VecDoc),
            "serde" => measure!(SerdeDoc),
            "table" => {
                let (doc, stats) = parser
                    .parse_slice::<par_toml::Table>(black_box(&bytes))
                    .unwrap();
                let rows = black_box(&doc)["record"].as_array().unwrap();
                assert_eq!(
                    rows.last().unwrap()["id"].as_integer(),
                    Some(rows.len() as i64)
                );
                (rows.len(), Some(stats))
            }
            "spanner" | "spanner-dom" => {
                (spanner::parse(black_box(&bytes), mode == "spanner"), None)
            }
            "spanner-split" => (spanner::split(black_box(&bytes), kib * 1024, None), None),
            "whole" => (
                black_box(toml::from_slice::<VecDoc>(black_box(&bytes)).unwrap())
                    .record
                    .len(),
                None,
            ),
            _ => panic!("unknown mode: {mode}"),
        }
    };
    let (n, stats) = pool.install(run);
    let mut samples = Vec::new();
    for _ in 0..rounds {
        let cpu = ProcessTime::now();
        let start = Instant::now();
        let (count, _) = pool.install(run);
        samples.push((start.elapsed(), cpu.elapsed()));
        assert_eq!(count, n);
    }
    samples.sort();
    let sec = samples[rounds / 2].0.as_secs_f64();
    println!(
        "{mode} t={} block={kib}KiB n={n} bytes={} rounds={rounds} median={:.3}ms {:.1}MiB/s min={:.3}ms max={:.3}ms cpu/wall={:.2} {stats:?}",
        pool.current_num_threads(),
        bytes.len(),
        sec * 1e3,
        bytes.len() as f64 / 1048576.0 / sec,
        samples[0].0.as_secs_f64() * 1e3,
        samples[rounds - 1].0.as_secs_f64() * 1e3,
        samples[rounds / 2].1.as_secs_f64() / sec
    );
}
