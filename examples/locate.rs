//! Matched sparse-edit benchmark. The only query inputs are row and string.
//! File-backed implementations share Editor's reader, planner and saver.
//! The block adapters below deliberately assume the generated fixture layout.
#![forbid(unsafe_code)]
#[path = "support/peak.rs"]
mod peak;
mod support;
use cpu_time::ProcessTime;
use memchr::memmem;
use rayon::prelude::*;
use shiori_edit::{Editor, FULL, Plan, ReadAt, STREAM, SaveOptions, Segment, quote};
use std::borrow::Cow;
use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;

struct Request {
    row: usize,
    value: String,
}

fn read(ed: &Editor<impl ReadAt>, range: Range<usize>) -> Cow<'_, [u8]> {
    if let Some(bytes) = ed.source().as_bytes() {
        return Cow::Borrowed(&bytes[range]);
    }
    let mut buf = vec![0; range.len()];
    ed.read_at(range.start as u64, &mut buf).unwrap();
    Cow::Owned(buf)
}

fn whole(ed: &Editor<impl ReadAt>, requests: &[Request], mode: &str) -> Vec<Range<usize>> {
    let buf = read(ed, 0..ed.source_len() as usize);
    let text = simdutf8::basic::from_utf8(&buf).unwrap();
    if mode == "spanner" {
        let arena = toml_spanner::Arena::new();
        let doc = toml_spanner::parse(text, &arena).unwrap();
        let rows = doc["record"].as_array().unwrap();
        requests
            .iter()
            .map(|r| rows[r.row]["name"].span().range())
            .collect()
    } else {
        let doc = toml_edit::Document::parse(text).unwrap();
        let rows = doc["record"].as_array_of_tables().unwrap();
        requests
            .iter()
            .map(|r| rows.get(r.row).unwrap()["name"].span().unwrap())
            .collect()
    }
}

const HEADER: &[u8] = b"[[record]]\n";
const BLOCK: usize = 512 * 1024;

// This fixture has short records, LF endings and no header-like string data.
// A real array-of-tables resolver must prove the cuts or fall back.
fn cut(ed: &Editor<impl ReadAt>, offset: usize) -> usize {
    let len = ed.source_len() as usize;
    if offset == 0 || offset >= len {
        return offset.min(len);
    }
    let probe = read(ed, offset..len.min(offset + 8192));
    offset + memmem::find(&probe, HEADER).expect("fixture header near boundary")
}

fn indexed_rows(ed: &Editor<impl ReadAt>, requests: &[Request], mode: &str) -> Vec<Range<usize>> {
    let len = ed.source_len() as usize;
    let finder = memmem::Finder::new(HEADER);
    let parts: Vec<_> = (0..len.div_ceil(BLOCK))
        .into_par_iter()
        .map(|i| {
            let start = cut(ed, i * BLOCK);
            let end = cut(ed, (i + 1) * BLOCK);
            let buf = read(ed, start..end);
            let mut offsets = Vec::with_capacity(buf.len() / 128 + 1);
            match mode {
                "lex" => {
                    let s = simdutf8::basic::from_utf8(&buf).unwrap();
                    for token in toml_parser::Source::new(s).lex() {
                        if token.kind() == toml_parser::lexer::TokenKind::LeftSquareBracket {
                            let at = token.span().start();
                            if buf[at..].starts_with(HEADER) {
                                offsets.push(at as u32);
                            }
                        }
                    }
                }
                "memmem" => offsets.extend(finder.find_iter(&buf).map(|p| p as u32)),
                _ => unreachable!(),
            }
            offsets.push(buf.len() as u32);
            (start, offsets)
        })
        .collect();
    let mut first = 0;
    let mut queries = requests.iter().peekable();
    let mut selected = Vec::with_capacity(requests.len());
    for (start, offsets) in parts {
        let next = first + offsets.len() - 1;
        while let Some(q) = queries.next_if(|q| q.row < next) {
            let i = q.row - first;
            selected.push(start + offsets[i] as usize..start + offsets[i + 1] as usize);
        }
        first = next;
    }
    assert!(queries.next().is_none());
    // Parse only the requested records, including their TOML keys and values.
    selected
        .into_par_iter()
        .map(|row| {
            let start = row.start;
            let buf = read(ed, row);
            let arena = toml_spanner::Arena::new();
            let doc = toml_spanner::parse(std::str::from_utf8(&buf).unwrap(), &arena).unwrap();
            let span = doc["record"][0]["name"].span().range();
            start + span.start..start + span.end
        })
        .collect()
}

fn batch(ed: &mut Editor<impl ReadAt>, requests: &[Request]) {
    ed.batch(|b| {
        for q in requests {
            b.section("record")
                .at(q.row)
                .key("name")
                .value::<String>(&q.value);
        }
    })
    .unwrap();
}

// All requests are length-preserving, so output and original offsets coincide.
fn positions(plan: &Plan<'_, impl ReadAt>, requests: &[Request]) -> Vec<Range<u64>> {
    let spans: Vec<_> = plan
        .segments()
        .filter_map(|(range, part)| matches!(part, Segment::Text(_)).then_some(range))
        .collect();
    assert_eq!(spans.len(), requests.len());
    spans
}

fn stage(ed: &mut Editor<impl ReadAt>, requests: &[Request], mode: &str) {
    if mode == "batch" {
        batch(ed, requests);
    } else {
        let spans = match mode {
            "spanner" | "toml-edit" => whole(ed, requests, mode),
            "lex" | "memmem" => indexed_rows(ed, requests, mode),
            _ => panic!("unknown mode {mode}"),
        };
        assert_eq!(spans.len(), requests.len());
        for (span, q) in spans.into_iter().zip(requests) {
            let value = quote(&q.value);
            assert_eq!(value.len(), span.len());
            ed.replace(span.start as u64..span.end as u64, value)
                .unwrap();
        }
    }
}

fn run(
    ed: &mut Editor,
    requests: &[Request],
    mode: &str,
    dest: Option<&Path>,
) -> (Vec<Range<u64>>, u64, bool) {
    stage(ed, requests, mode);
    let plan = ed.plan().unwrap();
    assert_eq!(plan.len(), ed.source_len());
    let spans = positions(&plan, requests);
    if let Some(dest) = dest {
        let stats = plan.save(dest, SaveOptions::default()).unwrap();
        let expected = if stats.cloned {
            spans.iter().map(|r| r.end - r.start).sum::<u64>()
        } else {
            plan.len()
        };
        assert_eq!(stats.written_bytes, expected);
        return (spans, stats.written_bytes, stats.cloned);
    }
    (spans, 0, false)
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        args.len(),
        7,
        "FILE METHOD THREADS ROUNDS memory|plan|full|reuse|save|full-save REQUESTS DEST"
    );
    let input = Path::new(&args[0]);
    let mode = &args[1];
    let threads: usize = args[2].parse().unwrap();
    let rounds: usize = args[3].parse().unwrap();
    let phase = &args[4];
    let requests: Vec<_> = fs::read_to_string(&args[5])
        .unwrap()
        .lines()
        .map(|line| {
            let (row, value) = line.split_once(' ').unwrap();
            Request {
                row: row.parse().unwrap(),
                value: value.to_owned(),
            }
        })
        .collect();
    assert!(!requests.is_empty() && requests.windows(2).all(|p| p[0].row < p[1].row));
    let dest = Path::new(&args[6]);
    assert!(
        threads > 0
            && rounds % 2 == 1
            && matches!(
                phase.as_str(),
                "memory" | "plan" | "full" | "reuse" | "save" | "full-save"
            )
    );
    let resident = (phase == "memory").then(|| {
        let ed = Editor::open_with_mode(input, FULL).unwrap();
        support::lock_buffers(ed.as_bytes().unwrap().len());
        ed
    });
    let mut session = (phase == "reuse").then(|| {
        assert_eq!(mode, "batch");
        Editor::open_with_mode(input, STREAM).unwrap()
    });
    let loading = if matches!(phase.as_str(), "full" | "full-save") {
        FULL
    } else {
        STREAM
    };
    let saving = phase.ends_with("save");
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    let mut task = || {
        pool.install(|| match resident.as_ref() {
            Some(source) => {
                let mut ed = Editor::from_source(source.as_bytes().unwrap());
                stage(&mut ed, &requests, mode);
                let plan = ed.plan().unwrap();
                assert_eq!(plan.len(), ed.source_len());
                (positions(&plan, &requests), 0, false)
            }
            None => {
                if let Some(ed) = session.as_mut() {
                    ed.clear();
                    run(ed, &requests, mode, None)
                } else {
                    let mut ed = Editor::open_with_mode(input, loading).unwrap();
                    run(&mut ed, &requests, mode, saving.then_some(dest))
                }
            }
        })
    };
    let first = task();
    let mut samples = Vec::new();
    for _ in 0..rounds {
        let cpu = ProcessTime::now();
        let start = Instant::now();
        let current = task();
        samples.push((start.elapsed(), cpu.elapsed()));
        assert_eq!(current, first);
    }
    let (spans, written, cloned) = first;
    if !saving {
        let mut output = fs::File::create(dest).unwrap();
        for (q, span) in requests.iter().zip(&spans) {
            writeln!(output, "{} {} {}", q.row, span.start, span.end).unwrap();
        }
    }
    samples.sort();
    let (elapsed, cpu) = samples[rounds / 2];
    let sec = elapsed.as_secs_f64();
    peak::report_peak();
    println!(
        "{mode}-{phase} t={threads} n={} bytes={} rounds={rounds} median={:.3}ms min={:.3}ms max={:.3}ms cpu/wall={:.2} written={written} cloned={}",
        requests.len(),
        fs::metadata(input).unwrap().len(),
        sec * 1e3,
        samples[0].0.as_secs_f64() * 1e3,
        samples[rounds - 1].0.as_secs_f64() * 1e3,
        cpu.as_secs_f64() / sec,
        cloned
    );
}
