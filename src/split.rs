//! Prove boundaries before delivering records or decoding quoted arrays.
//! Ordinary tables and numeric arrays can try adjacent slices independently
//! and repair a small number of seams after their workers join.
use crate::{Input, Parser};
use memchr::{memchr, memmem::Finder};
use rayon::prelude::*;
use std::ops::Range;

/// Result of walking from a known value boundary toward a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Walk {
    Boundary(usize),
    /// The input ended first. Holds the start of the final open record.
    End(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cuts {
    pub starts: Vec<usize>,
    pub end: usize,
}

impl Cuts {
    /// Prove candidate intervals in parallel. Only reuse a proof whose
    /// start agrees with the preceding interval. Limit speculative walks
    /// so a false start cannot send every worker to the end of the file.
    pub fn prove(
        length: usize,
        from: usize,
        last: bool,
        block: usize,
        candidate: impl Fn(usize, usize) -> Option<usize> + Sync,
        prove: impl Fn(usize, usize, usize) -> Option<Walk> + Sync,
    ) -> Self {
        let len = length - from;
        let count = (len / block).clamp(1, 65_536);
        if last && count == 1 {
            return Cuts {
                starts: vec![from],
                end: length,
            };
        }
        let nominal = |i: usize| from + i * (len / count) + i.min(len % count);
        // The final block looks for a boundary past the end, which never exists.
        let target = |i: usize| nominal(i + 1) + usize::from(i + 1 == count);
        let blocks: Vec<_> = (0..count)
            .into_par_iter()
            .map(|i| {
                let start = match i {
                    0 => from,
                    _ => candidate(nominal(i), nominal(i + 1))?,
                };
                let reach = nominal((i + 4).min(count));
                Some((start, prove(start, target(i), reach)?))
            })
            .collect();

        let mut starts = Vec::with_capacity(count);
        let mut at = from;
        let mut end = length;
        for (i, block) in blocks.into_iter().enumerate() {
            // A long record can cover several blocks, with or without a
            // candidate of their own.
            if at >= target(i) {
                continue;
            }
            starts.push(at);
            let walk = match block {
                Some((start, walk)) if start == at => Some(walk),
                _ => prove(at, target(i), length),
            };
            match walk.unwrap_or(Walk::End(at)) {
                Walk::Boundary(next) => at = next,
                Walk::End(open) => {
                    if !last {
                        end = open;
                    }
                    break;
                }
            }
        }
        if starts.last() == Some(&end) {
            starts.pop();
        }
        Cuts { starts, end }
    }

    pub fn decode<'a, R: Send>(
        &self,
        input: Input<'a>,
        work: impl Fn(&'a str, usize) -> Option<R> + Sync,
    ) -> Option<Vec<R>> {
        let run = |i: usize| {
            let start = self.starts[i];
            let end = self.starts.get(i + 1).copied().unwrap_or(self.end);
            work(input.text(start..end)?, start)
        };
        if self.starts.len() == 1 {
            Some(vec![run(0)?])
        } else {
            (0..self.starts.len()).into_par_iter().map(run).collect()
        }
    }
}

/// The newline is retained by the *preceding* block. Searching one nominal
/// window per boundary bounds work even for a single enormous record.
pub(crate) fn lines<'a, R: Send>(
    input: Input<'a>,
    range: Range<usize>,
    parser: Parser,
    marker: &[u8],
    work: impl Fn(&'a str, usize) -> Option<R> + Sync,
) -> Option<Vec<R>> {
    let finder = Finder::new(marker);
    run(
        input,
        range,
        parser,
        |bytes, at, end| {
            let limit = end.saturating_add(marker.len() - 1).min(bytes.len());
            let search = &bytes[at - 1..limit];
            // The needle begins with LF. If no anchor is close, a newline is
            // useful for splitting e.g. long stretches of comment-only lines.
            let i = finder
                .find(search)
                .filter(|i| *i < end - at)
                .or_else(|| memchr(b'\n', &bytes[at - 1..end - 1]))?;
            Some(at + i)
        },
        work,
    )
}

pub(crate) fn commas<'a, R: Send>(
    input: Input<'a>,
    range: Range<usize>,
    parser: Parser,
    work: impl Fn(&'a str, usize) -> Option<R> + Sync,
) -> Option<Vec<R>> {
    let bytes = input.bytes().get(range.clone())?;
    if matches!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()),
        Some(b'"' | b'\'')
    ) {
        // A comma inside a string cannot split an array. Follow complete
        // quoted values from a known start, just as for record headers.
        let candidate = |lo, hi| {
            memchr::memchr_iter(b',', &bytes[lo - 1..hi - 1])
                .map(|n| lo + n)
                .find(|&at| matches!(bytes[at], b'"' | b'\'' | b' ' | b'\t' | b'\n' | b'\r'))
        };
        let prove = |mut at: usize, target, reach| {
            let bytes = &bytes[..reach];
            while let Some(n) = memchr::memchr3(b',', b'"', b'\'', &bytes[at..]) {
                at += n;
                if bytes[at] == b',' {
                    at += 1;
                    if at >= target {
                        return Some(Walk::Boundary(at));
                    }
                } else {
                    at += crate::quoted::skip(&bytes[at..]);
                }
            }
            (reach == range.len()).then_some(Walk::End(at))
        };
        let cuts = Cuts::prove(bytes.len(), 0, true, parser.block_bytes, candidate, prove);
        let body = match input {
            Input::Bytes(_) => Input::Bytes(bytes),
            Input::Text(s) => Input::Text(s.get(range.clone())?),
        };
        return cuts.decode(body, |s, at| work(s, range.start + at));
    }
    run(
        input,
        range,
        parser,
        |bytes, at, end| {
            let comma = memchr(b',', &bytes[at - 1..end - 1]);
            comma
                .map(|i| at + i)
                .or_else(|| (end == bytes.len()).then_some(end))
        },
        work,
    )
}

fn run<'a, R: Send>(
    input: Input<'a>,
    range: Range<usize>,
    parser: Parser,
    next: impl Fn(&[u8], usize, usize) -> Option<usize> + Sync,
    work: impl Fn(&'a str, usize) -> Option<R> + Sync,
) -> Option<Vec<R>> {
    let bytes = input.bytes().get(range.clone())?;
    // Round down to avoid a tiny final block. A small input never starts Rayon.
    let count = (bytes.len() / parser.block_bytes).clamp(1, 65_536);
    if count == 1 {
        return Some(vec![work(input.text(range.clone())?, range.start)?]);
    }
    let nominal = |i: usize| i * (bytes.len() / count) + i.min(bytes.len() % count);
    let cut = |i| {
        if i == 0 || i == count {
            return Some(nominal(i));
        }
        next(bytes, nominal(i), nominal(i + 1))
    };
    let decode_span = |i, j| {
        let lo = cut(i)?;
        let hi = cut(j)?;
        debug_assert!(lo <= hi);
        work(
            input.text(range.start + lo..range.start + hi)?,
            range.start + lo,
        )
    };
    let mut blocks: Vec<Option<R>> = (0..count)
        .into_par_iter()
        .map(|i| decode_span(i, i + 1))
        .collect();

    // A fake header in a multiline literal can leave a broken left block
    // and a plausible right one. Throw both away and parse across the seam.
    // Bound the *total* speculative retries even on pathological inputs.
    let mut result = Vec::with_capacity(count);
    let mut retries = 8usize;
    let mut i = 0;
    while i < count {
        if let Some(item) = blocks[i].take() {
            result.push(item);
            i += 1;
            continue;
        }
        let mut j = i + 2;
        loop {
            if j > count || retries == 0 {
                return None;
            }
            retries -= 1;
            if let Some(item) = decode_span(i, j) {
                result.push(item);
                i = j;
                break;
            }
            j += 1;
        }
    }
    Some(result)
}
