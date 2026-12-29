//! End-to-end file benchmarks. Input open/read, staging, rename and drop
//! are timed. Workload construction and verification run outside the timer.
use cpu_time::ProcessTime;
use rayon::ThreadPoolBuilder;
use shiori_edit::{Editor, SaveOptions, SaveStats};
use std::fs::{self, File};
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

struct Patch {
    row: usize,
    span: Range<usize>,
    text: String,
}

fn patches(path: &Path) -> Vec<Patch> {
    let source = fs::read_to_string(path).unwrap();
    let mut result = Vec::new();
    for line in source.lines() {
        let mut fields = line.split_whitespace().map(|s| s.parse::<usize>().unwrap());
        let row = fields.next().unwrap();
        let span = fields.next().unwrap()..fields.next().unwrap();
        let text = format!("\"{}\"", "X".repeat(span.len() - 2));
        result.push(Patch { row, span, text });
    }
    assert!(!result.is_empty());
    result
}

enum Positions {
    Names(shiori_edit::ValueIndex),
    Lines(std::collections::HashMap<u64, Range<u64>>, Vec<u64>),
}

impl Positions {
    fn build(path: &Path, mode: &str) -> Self {
        let ed = Editor::open(path).unwrap();
        if mode == "names" {
            return Self::Names(ed.index(|h, k| h == "[[record]]" && k == "name").unwrap());
        }
        let mut row = 0usize;
        let mut keys = Vec::new();
        let lines = ed
            .index_lines(|a| {
                if a.header != "[[record]]" || a.key != "name" {
                    return false;
                }
                row += 1;
                if row.is_multiple_of(10_000) {
                    keys.push(a.line);
                    return true;
                }
                false
            })
            .unwrap();
        Self::Lines(lines, keys)
    }

    fn lookup(&self, n: usize, patch: &Patch) -> &Range<u64> {
        match self {
            Self::Names(index) => &index.get("[[record]]", "name", patch.row).unwrap().value,
            Self::Lines(lines, keys) => &lines[&keys[n]],
        }
    }

    fn measure(path: &Path, mode: &str, patches: &[Patch]) -> Self {
        use std::hint::black_box;
        // A fresh process per build keeps the measured peak independent
        // of how many freed index allocations the system allocator caches.
        let start = Instant::now();
        let index = Self::build(path, mode);
        let build = start.elapsed();
        for (n, p) in patches.iter().enumerate() {
            assert_eq!(
                index.lookup(n, p),
                &(p.span.start as u64..p.span.end as u64)
            );
        }
        let mut times = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            for _ in 0..10_000 {
                for (n, p) in patches.iter().enumerate() {
                    black_box(black_box(&index).lookup(n, black_box(p)).clone());
                }
            }
            times.push(start.elapsed());
        }
        times.sort();
        let entries = match &index {
            Self::Names(names) => names.len(),
            Self::Lines(lines, _) => lines.len(),
        };
        println!(
            "{mode} entries={entries} build={:.3}ms hot_lookup={:.2}ns",
            build.as_secs_f64() * 1000.0,
            times[3].as_secs_f64() * 1e9 / (patches.len() * 10_000) as f64
        );
        index
    }
}

fn shiori(
    input: &Path,
    dest: &Path,
    patches: &[Patch],
    mode: &str,
    block_bytes: usize,
    index: Option<&Positions>,
) -> SaveStats {
    let mut ed = Editor::open(input).unwrap();
    match mode {
        "batch" | "batch-plan" | "batch-sync" => {
            let count = ed
                .batch(|b| {
                    for patch in patches {
                        b.section("record")
                            .at(patch.row)
                            .key("name")
                            .value::<String>(&patch.text[1..patch.text.len() - 1]);
                    }
                })
                .unwrap();
            assert_eq!(count, patches.len());
        }
        "scan" | "scan-auto" | "scan-plan" => {
            let mut row = 0;
            let mut next = 0;
            let n = ed
                .rewrite(|a| {
                    if a.header != "[[record]]" || a.key != "name" {
                        return None;
                    }
                    let index = row;
                    row += 1;
                    let patch = patches.get(next).filter(|p| p.row == index)?;
                    assert_eq!(a.value, patch.span.start as u64..patch.span.end as u64);
                    next += 1;
                    Some(patch.text.clone())
                })
                .unwrap();
            assert_eq!(n, patches.len());
        }
        "names" | "lines" => {
            let index = index.unwrap();
            for (n, p) in patches.iter().enumerate() {
                ed.replace(index.lookup(n, p).clone(), p.text.clone())
                    .unwrap();
            }
        }
        "auto" | "full" => {
            for p in patches {
                ed.replace(p.span.start as u64..p.span.end as u64, p.text.clone())
                    .unwrap();
            }
        }
        _ => panic!("unknown mode {mode}"),
    }
    let plan = ed.plan().unwrap();
    if matches!(mode, "batch-plan" | "scan-plan") {
        let spans = plan.segments().filter_map(|(range, segment)| {
            matches!(segment, shiori_edit::Segment::Text(_)).then_some(range)
        });
        assert!(
            spans.eq(patches
                .iter()
                .map(|p| p.span.start as u64..p.span.end as u64))
        );
        return SaveStats {
            output_bytes: plan.len(),
            written_bytes: 0,
            cloned: false,
            tasks: 0,
        };
    }
    let opts = SaveOptions {
        block_bytes,
        clone_unchanged: matches!(
            mode,
            "auto" | "scan-auto" | "batch" | "batch-sync" | "names" | "lines"
        ),
        sync_file: mode == "batch-sync",
    };
    plan.save(dest, opts).unwrap()
}

// Parse the whole document for its spans, then output slices directly from
// the input to avoid charging these libraries for formatting or a second DOM.
fn indexed(input: &Path, dest: &Path, patches: &[Patch], mode: &str) -> SaveStats {
    let bytes = fs::read(input).unwrap();
    let s = std::str::from_utf8(&bytes).unwrap();
    let spans: Vec<_> = if mode == "spanner-edit" {
        let arena = toml_spanner::Arena::new();
        let doc = toml_spanner::parse(s, &arena).unwrap();
        patches
            .iter()
            .map(|p| doc["record"][p.row]["name"].span().range())
            .collect()
    } else {
        let doc = toml_edit::Document::parse(s).unwrap();
        let rows = doc["record"].as_array_of_tables().unwrap();
        patches
            .iter()
            .map(|p| rows.get(p.row).unwrap()["name"].span().unwrap())
            .collect()
    };
    let dir = tempfile::tempdir_in(dest.parent().unwrap()).unwrap();
    let stage = dir.path().join("output");
    let mut out = File::create_new(&stage).unwrap();
    let mut pos = 0;
    for (p, span) in patches.iter().zip(spans) {
        assert_eq!(span, p.span);
        out.write_all(&bytes[pos..span.start]).unwrap();
        out.write_all(p.text.as_bytes()).unwrap();
        pos = span.end;
    }
    out.write_all(&bytes[pos..]).unwrap();
    drop(out);
    fs::rename(&stage, dest).unwrap();
    SaveStats {
        output_bytes: bytes.len() as u64,
        written_bytes: bytes.len() as u64,
        cloned: false,
        tasks: 1,
    }
}

// A second workload changes every name without retaining any offsets.
fn dense(input: &Path, dest: &Path) -> (SaveStats, usize) {
    let ed = Editor::open(input).unwrap();
    let dir = tempfile::tempdir_in(dest.parent().unwrap()).unwrap();
    let stage = dir.path().join("output");
    let file = File::create_new(&stage).unwrap();
    let count = ed
        .rewrite_to(file, |a| {
            (a.header == "[[record]]" && a.key == "name").then(|| {
                let len = (a.value.end - a.value.start) as usize;
                format!("\"{}\"", "X".repeat(len - 2))
            })
        })
        .unwrap();
    fs::rename(&stage, dest).unwrap();
    let bytes = ed.source_len();
    (
        SaveStats {
            output_bytes: bytes,
            written_bytes: bytes,
            cloned: false,
            tasks: 1,
        },
        count as usize,
    )
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(
        (6..=7).contains(&args.len()),
        "FILE MODE THREADS ROUNDS MANIFEST DEST [block KiB]"
    );
    let input = Path::new(&args[0]);
    let mode = args[1].as_str();
    let threads: usize = args[2].parse().unwrap();
    let rounds: usize = args[3].parse().unwrap();
    let changes = if mode == "dense" {
        Vec::new()
    } else {
        patches(Path::new(&args[4]))
    };
    let dest = Path::new(&args[5]);
    let kib = args.get(6).map_or(512, |s| s.parse().unwrap());
    assert!(rounds > 0 && threads > 0);
    let pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    let index =
        matches!(mode, "names" | "lines").then(|| Positions::measure(input, mode, &changes));
    let run = || match mode {
        "dense" => dense(input, dest),
        "spanner-edit" | "toml-edit" => (indexed(input, dest, &changes, mode), changes.len()),
        _ => (
            shiori(input, dest, &changes, mode, kib * 1024, index.as_ref()),
            changes.len(),
        ),
    };
    let (stats, n) = pool.install(run);
    let mut samples = Vec::new();
    for _ in 0..rounds {
        let cpu = ProcessTime::now();
        let start = Instant::now();
        let (current, count) = pool.install(run);
        samples.push((start.elapsed(), cpu.elapsed()));
        assert_eq!(count, n);
        assert_eq!(current.cloned, stats.cloned);
        assert_eq!(current.written_bytes, stats.written_bytes);
    }
    samples.sort();
    let (elapsed, cpu) = samples[rounds / 2];
    let sec = elapsed.as_secs_f64();
    println!(
        "{mode} t={threads} n={} bytes={} rounds={rounds} median={:.3}ms min={:.3}ms max={:.3}ms cpu/wall={:.2} written={} cloned={} tasks={} block={kib}KiB",
        n,
        stats.output_bytes,
        sec * 1e3,
        samples[0].0.as_secs_f64() * 1e3,
        samples[rounds - 1].0.as_secs_f64() * 1e3,
        cpu.as_secs_f64() / sec,
        stats.written_bytes,
        stats.cloned,
        stats.tasks
    );
}
