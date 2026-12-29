//! Prove record boundaries before running user callbacks.
//! Only confirmed boundaries are used to deserialize table blocks.
use crate::Input;
use memchr::memmem::Finder;
use rayon::prelude::*;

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
        work: impl Fn(&'a str, usize) -> Result<R, crate::Error> + Sync,
    ) -> Result<Vec<R>, crate::Error> {
        let run = |i: usize| {
            let start = self.starts[i];
            let end = self.starts.get(i + 1).copied().unwrap_or(self.end);
            let text = input.text(start..end).ok_or_else(|| {
                let at = std::str::from_utf8(&input.bytes()[start..end])
                    .map_or_else(|e| e.valid_up_to(), str::len);
                crate::decode::spanned(start + at, "invalid UTF-8")
            })?;
            work(text, start)
        };
        if self.starts.len() == 1 {
            Ok(vec![run(0)?])
        } else {
            (0..self.starts.len()).into_par_iter().map(run).collect()
        }
    }
}

/// Independent map blocks start only at an actual header for the selected
/// map. A header-looking line inside a string never goes to the decoder.
pub(crate) fn table_cuts(bytes: &[u8], start: usize, block: usize, marker: &[u8]) -> Cuts {
    let finder = Finder::new(marker);
    Cuts::prove(
        bytes.len(),
        start,
        true,
        block,
        |from, to| {
            let end = to.saturating_add(marker.len() - 1).min(bytes.len());
            finder
                .find(&bytes[from - 1..end])
                .map(|n| from + n)
                .filter(|at| *at < to)
        },
        |mut at, target, reach| {
            let part = &bytes[..reach];
            while at < reach {
                if at >= target && part[at..].starts_with(&marker[1..]) {
                    return Some(Walk::Boundary(at));
                }
                at = crate::inline::skip_line(part, at);
            }
            (reach == bytes.len()).then_some(Walk::End(at))
        },
    )
}
