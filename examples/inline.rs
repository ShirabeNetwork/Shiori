//! Run with benchmarks/inline.py. The spanner adapter requires this fixture's
//! one-record-per-line convention. Shiori makes no such assumption.
#[path = "support/peak.rs"]
mod peak;

use cpu_time::ProcessTime;
use memmap2::MmapMut;
use rayon::prelude::*;
use serde::Deserialize;
use shiori_parse::{Parser, Path, TomlDecode, TomlRow};
use std::{borrow::Cow, env, fs::File, hint::black_box, io::Read, time::Instant};
use toml_spanner::{Arena, Toml};

const HEADER: &[u8] = b"[Rule]\nrules = [\n";
const KEY: &str = "Rule.rules";
const BLOCK: usize = 256 * 1024;

#[derive(Debug, Deserialize, Toml, TomlDecode, PartialEq)]
struct Config<'a> {
    #[serde(rename = "Rule", borrow)]
    #[toml(rename = "Rule")]
    #[parallel(section)]
    rule: Section<'a>,
}

#[derive(Debug, Deserialize, Toml, TomlDecode, PartialEq)]
struct Section<'a> {
    #[serde(borrow)]
    #[parallel(inline)]
    rules: Vec<Rule<'a>>,
}

#[derive(Debug, Deserialize, Toml, TomlRow, PartialEq)]
struct Rule<'a> {
    id: u64,
    #[serde(borrow)]
    pattern: Cow<'a, str>,
    action: &'a str,
    ports: [u16; 2],
    active: bool,
}

fn selected(row: &Rule<'_>) -> bool {
    row.active && row.action == "allow"
}

fn spanner<'a>(input: &'a [u8], arena: &'a Arena) -> Vec<Rule<'a>> {
    let text = simdutf8::basic::from_utf8(input).unwrap();
    let mut doc = toml_spanner::parse(text, arena).unwrap();
    doc.to::<Config>().unwrap().rule.rules
}

// toml-spanner expects a document. Give each worker a valid subdocument,
// and keep both the backing bytes and arena alive until the Vec is consumed.
fn split(input: &[u8], expected: Option<&[Rule<'_>]>) -> usize {
    let body = input
        .strip_prefix(HEADER)
        .unwrap()
        .strip_suffix(b"]\n")
        .unwrap();
    let mut cuts = vec![0];
    for start in (BLOCK..body.len()).step_by(BLOCK) {
        let Some(n) = memchr::memchr(b'\n', &body[start..]) else {
            break;
        };
        let next = start + n + 1;
        if next < body.len() && next > *cuts.last().unwrap() {
            cuts.push(next);
        }
    }
    cuts.push(body.len());
    let mut shards: Vec<_> = (1..cuts.len())
        .map(|_| (Vec::new(), Arena::new()))
        .collect();
    let parts: Vec<_> = shards
        .par_iter_mut()
        .zip(cuts.par_windows(2))
        .map(|((bytes, arena), pair)| {
            let slice = &body[pair[0]..pair[1]];
            bytes.reserve_exact(HEADER.len() + slice.len() + 2);
            bytes.extend_from_slice(HEADER);
            bytes.extend_from_slice(slice);
            bytes.extend_from_slice(b"]\n");
            spanner(bytes, arena)
        })
        .collect();
    let mut rows = Vec::with_capacity(parts.iter().map(Vec::len).sum());
    for part in parts {
        rows.extend(part);
    }
    if let Some(expected) = expected {
        assert_eq!(rows, expected);
    }
    black_box(rows).len()
}

fn direct(bytes: &[u8]) -> Vec<Rule<'_>> {
    let (doc, stats) = Parser::default().parse_slice::<Config>(bytes).unwrap();
    assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
    doc.rule.rules
}

fn verify(path: &str, data: &[u8]) {
    let expected = toml::from_slice::<Config>(data).unwrap().rule.rules;
    assert_eq!(direct(data), expected);
    assert_eq!(spanner(data, &Arena::new()), expected);
    split(data, Some(&expected));
    let parser = Parser::default();
    macro_rules! compare_rows {
        ($source:expr) => {{
            let mut rows = expected.iter();
            let stats = $source
                .for_each_ordered(|_, row| assert_eq!(&row, rows.next().unwrap()))
                .unwrap();
            assert!(rows.next().is_none());
            assert_eq!(stats.general_rows, 0);
            assert_eq!(stats.rows, expected.len() as u64);
            stats
        }};
    }
    let full = compare_rows!(parser.inline_rows::<Rule>(KEY, data));
    let stream = compare_rows!(parser.inline_stream::<Rule>(KEY, File::open(path).unwrap()));
    let hits = expected.iter().filter(|row| selected(row)).count();
    println!(
        "verified rows={} hits={hits} bytes={} memory={full:?} stream={stream:?}",
        expected.len(),
        data.len()
    );
}

fn main() {
    let args: Vec<_> = env::args().collect();
    let [_, path, mode, workers, rounds] = args.as_slice() else {
        panic!(
            "usage: inline FILE verify|vec|spanner|split|serde|count|stream-count THREADS ROUNDS"
        );
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers.parse().unwrap())
        .build()
        .unwrap();
    let rounds: usize = rounds.parse().unwrap();
    let size = std::fs::metadata(path).unwrap().len() as usize;
    let locked = env::var_os("SHIORI_MLOCK").is_some() && mode != "stream-count";
    let input = (mode != "stream-count").then(|| {
        let mut bytes = MmapMut::map_anon(size).unwrap();
        File::open(path).unwrap().read_exact(&mut bytes).unwrap();
        if locked {
            #[cfg(unix)]
            bytes
                .lock()
                .expect("raise the memlock limit or unset SHIORI_MLOCK");
            #[cfg(not(unix))]
            panic!("SHIORI_MLOCK requires Unix");
        }
        bytes
    });
    let bytes = input.as_deref().unwrap_or_default();
    if mode == "verify" {
        return pool.install(|| verify(path, bytes));
    }
    let run = || {
        let data = black_box(bytes);
        let parser = Parser::default();
        match mode.as_str() {
            "vec" => black_box(direct(data)).len(),
            "spanner" => black_box(spanner(data, &Arena::new())).len(),
            "split" => split(data, None),
            "serde" => black_box(toml::from_slice::<Config>(data).unwrap())
                .rule
                .rules
                .len(),
            "count" => parser
                .inline_rows::<Rule>(KEY, data)
                .filter(selected)
                .count()
                .unwrap() as usize,
            "stream-count" => parser
                .inline_stream::<Rule>(KEY, File::open(path).unwrap())
                .filter(selected)
                .count()
                .unwrap() as usize,
            _ => panic!("unknown mode {mode}"),
        }
    };
    let n = pool.install(run);
    let mut samples = Vec::new();
    for _ in 0..rounds {
        let cpu = ProcessTime::now();
        let start = Instant::now();
        let result = pool.install(run);
        samples.push((start.elapsed(), cpu.elapsed()));
        assert_eq!(result, n);
    }
    samples.sort();
    let (wall, cpu) = samples[rounds / 2];
    peak::report_peak();
    println!(
        "{mode} t={} n={n} bytes={size} locked={locked} rounds={rounds} median={:.3}ms cpu/wall={:.2}",
        pool.current_num_threads(),
        wall.as_secs_f64() * 1000.,
        cpu.as_secs_f64() / wall.as_secs_f64(),
    );
}
