//! Each task calculates both cuts locally. The two owners of a cut run the
//! same bounded search. There is no shared cursor, offset array or index pass.
use crate::{Input, Parser};
use memchr::{memchr, memmem::Finder};
use rayon::prelude::*;
use std::ops::Range;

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
