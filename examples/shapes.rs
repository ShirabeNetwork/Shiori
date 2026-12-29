//! Two synthetic layouts with no external fixtures.
use par_toml::{Chunks, Parser, Stats, TomlDecode};
use rayon::ThreadPoolBuilder;
use serde::Deserialize;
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

fn bench(name: &str, s: &str, run: impl Fn(&[u8]) -> (usize, Stats) + Sync, expected: usize) {
    for threads in [1, 4, 10] {
        let pool = ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        let (n, stats) = pool.install(|| run(s.as_bytes()));
        assert_eq!(n, expected);
        let mut times = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            let (count, _) = pool.install(|| run(black_box(s.as_bytes())));
            times.push(start.elapsed());
            assert_eq!(count, n);
        }
        times.sort();
        println!(
            "{name} t={threads} bytes={} n={n} median={:.3}ms {stats:?}",
            s.len(),
            times[3].as_secs_f64() * 1000.
        );
    }
}

fn main() {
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
