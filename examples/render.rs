//! Materialize a prepared edit plan in memory. Compare with a parallel
//! bulk copy and sparse fixed-length overwrites on the same buffers.
#![forbid(unsafe_code)]
mod support;
use cpu_time::ProcessTime;
use rayon::prelude::*;
use shiori_edit::Editor;
use std::{fs, hint::black_box, time::Instant};

const BLOCK: usize = 512 * 1024;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        args.len(),
        5,
        "FILE render|copy-patch THREADS ROUNDS MANIFEST"
    );
    let bytes = fs::read(&args[0]).unwrap();
    let mode = &args[1];
    let threads: usize = args[2].parse().unwrap();
    let rounds: usize = args[3].parse().unwrap();
    assert!(threads > 0 && rounds % 2 == 1);
    let mut out = vec![0; bytes.len()];
    support::lock_buffers(bytes.len() + out.len());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    let mut editor = Editor::from_source(bytes.as_slice());
    let mut patches = vec![];
    for line in fs::read_to_string(&args[4]).unwrap().lines() {
        let mut fields = line.split_whitespace().skip(1);
        let start = fields.next().unwrap().parse::<usize>().unwrap();
        let end = fields.next().unwrap().parse::<usize>().unwrap();
        let text = format!("\"{}\"", "X".repeat(end - start - 2));
        editor.replace(start as u64..end as u64, &text).unwrap();
        patches.push((start..end, text));
    }
    assert!(!patches.is_empty());
    let plan = editor.plan().unwrap();
    assert_eq!(plan.len(), out.len() as u64);
    let mut run = || {
        pool.install(|| match mode.as_str() {
            "render" => plan.write_into(&mut out, BLOCK).unwrap(),
            "copy-patch" => {
                out.par_chunks_mut(BLOCK)
                    .zip(bytes.par_chunks(BLOCK))
                    .for_each(|(dst, src)| dst.copy_from_slice(src));
                for (range, text) in &patches {
                    out[range.clone()].copy_from_slice(text.as_bytes());
                }
            }
            _ => panic!("unknown mode {mode}"),
        });
        black_box(&out);
    };
    run();
    let mut samples = Vec::new();
    for _ in 0..rounds {
        let cpu = ProcessTime::now();
        let start = Instant::now();
        run();
        samples.push((start.elapsed(), cpu.elapsed()));
    }
    let mut pos = 0;
    for (range, text) in &patches {
        assert!(bytes[pos..range.start] == out[pos..range.start]);
        assert_eq!(&out[range.clone()], text.as_bytes());
        pos = range.end;
    }
    assert!(bytes[pos..] == out[pos..]);
    samples.sort();
    let (elapsed, cpu) = samples[rounds / 2];
    let sec = elapsed.as_secs_f64();
    println!(
        "{mode} t={threads} n={} bytes={} rounds={rounds} median={:.3}ms min={:.3}ms max={:.3}ms cpu/wall={:.2}",
        patches.len(),
        bytes.len(),
        sec * 1e3,
        samples[0].0.as_secs_f64() * 1e3,
        samples[rounds - 1].0.as_secs_f64() * 1e3,
        cpu.as_secs_f64() / sec,
    );
}
