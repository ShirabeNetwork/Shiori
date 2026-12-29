//! Synthetic layouts with no external fixtures. Pass `escaped` for the string workload.
use cpu_time::ProcessTime;
use rayon::{ThreadPoolBuilder, prelude::*};
use serde::Deserialize;
use shiori_parse::{Chunks, Parser, TomlDecode, TomlRow};
use std::{collections::BTreeMap, fmt::Write, hint::black_box, time::Instant};

#[derive(Deserialize, TomlDecode)]
struct Numbers {
    #[parallel(array)]
    samples: Chunks<u32>,
}

#[derive(Deserialize)]
struct Entry<'a> {
    id: u32,
    text: &'a str,
}
#[derive(Deserialize, TomlDecode)]
struct Groups<'a> {
    #[serde(borrow)]
    #[parallel(tables)]
    group: BTreeMap<String, Entry<'a>>,
}

fn bench<S: std::fmt::Debug + Send>(
    name: &str,
    s: &str,
    run: impl Fn(&[u8]) -> (usize, S) + Sync,
    expected: usize,
) {
    for threads in [1, 4, 10] {
        let pool = ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let (n, stats) = pool.install(|| run(s.as_bytes()));
        assert_eq!(n, expected);
        let mut times = Vec::new();
        for _ in 0..7 {
            let cpu = ProcessTime::now();
            let start = Instant::now();
            let (count, _) = pool.install(|| run(black_box(s.as_bytes())));
            times.push((start.elapsed(), cpu.elapsed()));
            assert_eq!(count, n);
        }
        times.sort();
        let (wall, cpu) = times[3];
        println!(
            "{name} t={threads} bytes={} n={n} median={:.3}ms cpu/wall={:.2} {stats:?}",
            s.len(),
            wall.as_secs_f64() * 1000.,
            cpu.as_secs_f64() / wall.as_secs_f64()
        );
    }
}

fn escaped() {
    #[derive(Deserialize, TomlRow)]
    struct Message {
        text: String,
    }
    #[derive(Deserialize, TomlDecode)]
    struct Messages {
        #[parallel(rows)]
        entry: Vec<Message>,
    }
    let row = r#"[[entry]]
text = "café \n\t\x21\u96ea\U0001F345\"\\"
"#;
    let input = row.repeat(10 * 1024 * 1024 / row.len());
    let sum = |doc: Messages| doc.entry.into_iter().map(|r| r.text.len()).sum::<usize>();
    let expected = sum(toml::from_str(&input).unwrap());
    let parser = Parser::default();
    bench(
        "escaped-vec",
        &input,
        |bytes| {
            let (doc, stats) = parser.parse_slice::<Messages>(bytes).unwrap();
            (sum(doc), stats)
        },
        expected,
    );
    bench(
        "escaped-ordered",
        &input,
        |bytes| {
            let mut total = 0;
            let stats = parser
                .rows::<Message>("entry", bytes)
                .map(|r| r.text.len())
                .for_each_ordered(|_, len| total += len)
                .unwrap();
            (total, stats)
        },
        expected,
    );
    bench(
        "escaped-fold",
        &input,
        |bytes| {
            let total = parser
                .rows::<Message>("entry", bytes)
                .fold(|| 0usize, |n, _, row| *n += row.text.len())
                .reduce(|a, b| a + b)
                .unwrap();
            (total, ())
        },
        expected,
    );
    // Same ordered callback and typed output. Force the full grammar on each row.
    #[derive(Deserialize, TomlRow)]
    #[parallel(serde)]
    struct ViaSerde {
        text: String,
    }
    bench(
        "escaped-serde",
        &input,
        |bytes| {
            let mut total = 0;
            let stats = parser
                .rows::<ViaSerde>("entry", bytes)
                .map(|r| r.text.len())
                .for_each_ordered(|_, len| total += len)
                .unwrap();
            (total, stats)
        },
        expected,
    );

    // Every generated record has the same width, so this adapter can skip
    // boundary discovery completely. Borrow the decoded strings from arenas.
    #[derive(toml_spanner::Toml)]
    struct Entry<'a> {
        text: &'a str,
    }
    #[derive(toml_spanner::Toml)]
    struct Entries<'a> {
        entry: Vec<Entry<'a>>,
    }
    let block = 256 * 1024 / row.len() * row.len();
    bench(
        "escaped-spanner",
        &input,
        |bytes| {
            let total = bytes
                .par_chunks(block)
                .map(|piece| {
                    let arena = toml_spanner::Arena::new();
                    let text = simdutf8::basic::from_utf8(piece).unwrap();
                    let mut doc = toml_spanner::parse(text, &arena).unwrap();
                    doc.to::<Entries>()
                        .unwrap()
                        .entry
                        .iter()
                        .map(|r| r.text.len())
                        .sum::<usize>()
                })
                .sum();
            (total, ())
        },
        expected,
    );
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("escaped") {
        return escaped();
    }
    let count = 8 * 1024 * 1024;
    let mut s = String::from("samples = [");
    s.push_str(&"1234567,".repeat(count));
    s.push(']');
    let p = Parser::default();
    bench(
        "flat",
        &s,
        |bytes| {
            let (doc, stats) = p.parse_slice::<Numbers>(bytes).unwrap();
            assert_eq!(doc.samples.iter().next_back(), Some(&1234567));
            (black_box(doc).samples.len(), stats)
        },
        count,
    );
    s.clear();
    let text = "a".repeat(448);
    for i in 0..131072 {
        writeln!(s, "[group.g{i:06}]\nid = {i}\ntext = '{text}'").unwrap();
    }
    bench(
        "tables",
        &s,
        |bytes| {
            let (doc, stats) = p.parse_slice::<Groups>(bytes).unwrap();
            let last = &doc.group["g131071"];
            assert_eq!((last.id, last.text), (131071, text.as_str()));
            (black_box(doc).group.len(), stats)
        },
        131072,
    );
}
