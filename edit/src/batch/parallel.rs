//! Sparse ordinal lookup for a trailing homogeneous array of tables.
//! Workers prove their own candidate cuts by parsing complete lexical
//! constructs. A cut in a multiline value leaves an unfinished left shard.
//! Never apply speculative locations to the plan before all shards succeed.
use crate::{Editor, scan::Event};
use memchr::memmem::Finder;
use rayon::prelude::*;
use std::io;
use std::ops::{ControlFlow, Range};

const BLOCK: u64 = 512 * 1024;
const PROBE: usize = 8192;
const STRIDE: usize = 64;
const WAVE: u64 = 256;

pub(super) struct Window {
    pub first: usize,
    pub range: Range<u64>,
}

struct Shard {
    count: usize,
    marks: Vec<u64>,
    end: u64,
}

fn summarize(editor: &Editor, range: Range<u64>, header: &str) -> Option<Shard> {
    let mut shard = Shard {
        count: 0,
        marks: Vec::new(),
        end: range.end,
    };
    let mut valid = true;
    let first = range.start == 0;
    editor
        .range_events(range, |event| {
            if let Event::Header { raw, line_start } = event {
                if raw == header {
                    if shard.count.is_multiple_of(STRIDE) {
                        shard.marks.push(line_start);
                    }
                    shard.count += 1;
                } else if !(first && shard.count == 0 && !raw.starts_with("[[")) {
                    valid = false;
                    return Ok(ControlFlow::Break(()));
                }
            }
            Ok(ControlFlow::Continue(()))
        })
        .ok()?;
    (valid && shard.count != 0).then_some(shard)
}

/// Return None for layouts that need the general, ordered resolver.
/// Revisit at most one short run per selected row, even across many blocks.
pub(super) fn windows(
    editor: &Editor,
    name: &str,
    mut selected: Vec<usize>,
) -> io::Result<Option<Vec<Window>>> {
    let len = editor.source_len();
    let blocks = len / BLOCK;
    if blocks < 2 {
        return Ok(None);
    }
    editor.unchanged()?;
    let marker = format!("\n[[{name}]]");
    let finder = Finder::new(marker.as_bytes());
    // Neighbours compute the same cut. No boundary array or serial prepass.
    let cut = |i: u64| -> Option<u64> {
        if i == 0 {
            return Some(0);
        }
        if i == blocks {
            return Some(len);
        }
        let start = (len / blocks) * i + i.min(len % blocks) - 1;
        let mut probe = [0; PROBE];
        editor.read_at(start, &mut probe).ok()?;
        finder.find(&probe).map(|pos| start + pos as u64 + 1)
    };

    selected.sort_unstable();
    let mut selected = selected.into_iter().peekable();
    let mut base = 0usize;
    let mut windows = Vec::new();
    let mut begin = 0;
    while begin < blocks {
        // Cap live summaries for files of arbitrary size. Collect in source
        // order. Only counts and one offset per 64 records cross the join.
        let n = (blocks - begin).min(WAVE) as usize;
        let shards: Vec<_> = (0..n)
            .into_par_iter()
            .map(|j| {
                let i = begin + j as u64;
                summarize(editor, cut(i)?..cut(i + 1)?, &marker[1..])
            })
            .collect();
        for shard in shards {
            let Some(shard) = shard else {
                return Ok(None);
            };
            let end = base
                .checked_add(shard.count)
                .ok_or_else(|| io::Error::other("too many rows"))?;
            while let Some(&row) = selected.peek().filter(|&&row| row < end) {
                let slot = (row - base) / STRIDE;
                let first = base + slot * STRIDE;
                let stop = first.saturating_add(STRIDE).min(end);
                let next = shard.marks.get(slot + 1).copied().unwrap_or(shard.end);
                windows.push(Window {
                    first,
                    range: shard.marks[slot]..next,
                });
                while selected.next_if(|&i| i < stop).is_some() {}
            }
            base = end;
        }
        begin += n as u64;
    }
    editor.unchanged()?;
    Ok(Some(windows))
}
