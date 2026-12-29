//! Sparse ordinal lookup for a trailing homogeneous array of tables.
//! Workers prove their own candidate cuts by parsing complete lexical
//! constructs. A cut in a multiline value leaves an unfinished left shard.
//! Never apply speculative locations to the plan before all shards succeed.
use crate::{
    Editor, Plan, ReadAt, Segment,
    scan::{Event, MAX_NAME},
};
use memchr::memmem::Finder;
use rayon::prelude::*;
use std::io;
use std::ops::{ControlFlow, Range};

const BLOCK: u64 = 512 * 1024;
const PROBE: usize = 8192;
const STRIDE: usize = 16;
const MAX_MARKS: usize = 65_536;
const WAVE: u64 = 256;

pub(super) struct Window {
    pub first: usize,
    pub range: Range<u64>,
}

struct Shard {
    count: usize,
    marks: Vec<u64>,
}

impl Shard {
    fn record(&mut self, offset: u64) {
        if self.count.is_multiple_of(STRIDE) {
            self.marks.push(offset);
        }
        self.count += 1;
    }
}

// Each class excludes newlines and the delimiters relevant in its context.
// Consume runs of ordinary bytes without branching on each delimiter.
const KEY: u8 = 1;
const ATOM: u8 = 2;
const TEXT: u8 = 4;
const CLASSES: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') {
            t[i] |= KEY | ATOM;
        }
        if matches!(b, b'+' | b'.' | b':') {
            t[i] |= ATOM;
        }
        if b >= b' ' && !matches!(b, b'"' | b'\'' | b'\\') {
            t[i] |= TEXT;
        }
        i += 1;
    }
    t
};

#[inline]
fn skip(bytes: &[u8], class: u8) -> &[u8] {
    let n = bytes
        .iter()
        .position(|&b| CLASSES[b as usize] & class == 0)
        .unwrap_or(bytes.len());
    &bytes[n..]
}

// Only accept complete single-line scalars or a flat array of them.
// Strings with escapes or embedded quotes take the general path.
#[inline]
fn assignment(bytes: &[u8]) -> Option<&[u8]> {
    let mut tail = skip(bytes, KEY);
    if tail.len() == bytes.len() || bytes.len() - tail.len() >= MAX_NAME as usize {
        return None;
    }
    tail = tail.strip_prefix(b" ").unwrap_or(tail).strip_prefix(b"=")?;
    tail = tail.strip_prefix(b" ").unwrap_or(tail);
    let array = tail.starts_with(b"[");
    if array {
        tail = &tail[1..];
    }
    loop {
        tail = match tail.split_first()? {
            (q @ (b'"' | b'\''), rest) => {
                let (close, rest) = skip(rest, TEXT).split_first()?;
                if q != close {
                    return None;
                }
                rest
            }
            (&b, rest) if CLASSES[b as usize] & ATOM != 0 => skip(rest, ATOM),
            _ => return None,
        };
        if !array {
            return Some(tail);
        }
        if let Some(after) = tail.strip_prefix(b"]") {
            return Some(after);
        }
        tail = tail.strip_prefix(b",")?;
        tail = tail.strip_prefix(b" ").unwrap_or(tail);
    }
}

// A block contains whole lines. A complex or incomplete line retries
// with the lexical scanner. A false cut then forces an ordered rescan.
fn simple_shard(bytes: &[u8], start: u64, header: &[u8]) -> Option<Shard> {
    let mut shard = Shard {
        count: 0,
        marks: Vec::with_capacity(bytes.len() / (128 * STRIDE) + 1),
    };
    let mut tail = bytes;
    while let Some(&b) = tail.first() {
        tail = match b {
            b'[' => {
                shard.record(start + (bytes.len() - tail.len()) as u64);
                tail.strip_prefix(header)?
            }
            b'\n' | b'\r' => tail,
            _ => assignment(tail)?,
        };
        tail = tail
            .strip_prefix(b"\r")
            .unwrap_or(tail)
            .strip_prefix(b"\n")?;
    }
    (shard.count != 0).then_some(shard)
}

fn lexical_shard(editor: &Editor<impl ReadAt>, range: Range<u64>, header: &str) -> Option<Shard> {
    let mut shard = Shard {
        count: 0,
        marks: Vec::new(),
    };
    let mut valid = true;
    let first = range.start == 0;
    editor
        .range_events(range, |event| {
            if let Event::Header { raw, line_start } = event {
                if raw == header {
                    shard.record(line_start);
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

/// Retain sparse header positions for a single verified array of tables.
/// Thin the index geometrically to bound memory even for very large files.
pub(crate) struct RowIndex {
    name: String,
    marks: Vec<(usize, u64)>,
    rows: usize,
    end: u64,
    gap: usize,
}

impl RowIndex {
    fn append(&mut self, shard: Shard) -> io::Result<()> {
        let next = self
            .rows
            .checked_add(shard.count)
            .ok_or_else(|| io::Error::other("too many rows"))?;
        for (i, offset) in shard.marks.into_iter().enumerate() {
            let row = self.rows + i * STRIDE;
            if self.marks.len() == MAX_MARKS {
                for j in 1..MAX_MARKS / 2 {
                    self.marks[j] = self.marks[j * 2];
                }
                self.marks.truncate(MAX_MARKS / 2);
                self.gap = self.gap.saturating_mul(2);
            }
            if self
                .marks
                .last()
                .is_none_or(|(last, _)| row - last >= self.gap)
            {
                self.marks.push((row, offset));
            }
        }
        self.rows = next;
        Ok(())
    }

    fn select(&self, mut selected: Vec<usize>) -> Vec<Window> {
        selected.sort_unstable();
        let mut windows = Vec::with_capacity(selected.len());
        let mut until = 0;
        for row in selected {
            if row >= self.rows {
                break;
            }
            if row < until {
                continue;
            }
            let slot = self.marks.partition_point(|&(n, _)| n <= row);
            let (first, start) = self.marks[slot - 1];
            let (stop, end) = self
                .marks
                .get(slot)
                .copied()
                .unwrap_or((self.rows, self.end));
            windows.push(Window {
                first,
                range: start..end,
            });
            until = stop;
        }
        windows
    }

    // Only Document's typed replacements can reuse an index across saves.
    // Header bytes must survive in an ordered Copy segment. Insertions or
    // raw edits can change scope, so their caller discards the whole index.
    pub(super) fn rebase(&mut self, plan: &Plan<'_>) -> bool {
        let mut marks = self.marks.iter_mut().peekable();
        for (out, segment) in plan.segments() {
            let Segment::Copy(src) = segment else {
                continue;
            };
            while let Some((_, at)) = marks.next_if(|m| m.1 < src.end) {
                if *at < src.start {
                    return false;
                }
                *at = out.start + (*at - src.start);
            }
        }
        self.end = plan.len();
        marks.next().is_none()
    }
}

// Read both cut probes and the interior together. Adjacent workers use
// exactly the same probe bytes and accept exactly the same boundary.
pub(super) fn build(editor: &Editor<impl ReadAt>, name: &str) -> io::Result<Option<RowIndex>> {
    let len = editor.source_len();
    let blocks = len / BLOCK;
    if blocks < 2 {
        return Ok(None);
    }
    let marker = format!("\n[[{name}]]");
    let finder = Finder::new(marker.as_bytes());
    let mut index = RowIndex {
        name: name.to_owned(),
        marks: Vec::new(),
        rows: 0,
        end: len,
        gap: STRIDE,
    };
    let boundary = |i: u64| (len / blocks) * i + i.min(len % blocks);
    let read = |scratch: &mut Vec<u8>, i: u64| -> io::Result<Option<Shard>> {
        let start = boundary(i).saturating_sub(1);
        let last = i + 1 == blocks;
        let right = boundary(i + 1) - 1;
        let end = if last { len } else { right + PROBE as u64 };
        let n = (end - start) as usize;
        let bytes = if let Some(resident) = editor.as_bytes() {
            let from = usize::try_from(start).map_err(|_| io::ErrorKind::UnexpectedEof)?;
            resident
                .get(from..)
                .and_then(|b| b.get(..n))
                .ok_or(io::ErrorKind::UnexpectedEof)?
        } else {
            if scratch.is_empty() {
                scratch.resize((len / blocks) as usize + PROBE + 1, 0);
            }
            editor.read_at(start, &mut scratch[..n])?;
            &scratch[..n]
        };
        let cut = |from: usize| {
            finder
                .find(&bytes[from..from + PROBE])
                .map(|pos| from + pos + 1)
        };
        let begin = if i == 0 {
            0
        } else if let Some(at) = cut(0) {
            at
        } else {
            return Ok(None);
        };
        let finish = if last {
            n
        } else if let Some(at) = cut((right - start) as usize) {
            at
        } else {
            return Ok(None);
        };
        let offset = start + begin as u64;
        Ok(
            simple_shard(&bytes[begin..finish], offset, &marker.as_bytes()[1..])
                .or_else(|| lexical_shard(editor, offset..start + finish as u64, &marker[1..])),
        )
    };

    let mut begin = 0;
    while begin < blocks {
        let n = (blocks - begin).min(WAVE) as usize;
        let shards: Vec<_> = (0..n)
            .into_par_iter()
            .with_min_len((n / (rayon::current_num_threads() * 2)).clamp(1, 8))
            .map_init(Vec::new, |scratch, j| read(scratch, begin + j as u64))
            .collect();
        for shard in shards {
            let Some(shard) = shard? else { return Ok(None) };
            index.append(shard)?;
        }
        begin += n as u64;
    }
    Ok(Some(index))
}

pub(super) fn windows(
    editor: &Editor<impl ReadAt>,
    name: &str,
    selected: Vec<usize>,
    cache: &mut Option<RowIndex>,
) -> io::Result<Option<Vec<Window>>> {
    editor.unchanged()?;
    if cache.as_ref().is_none_or(|index| index.name != name) {
        *cache = build(editor, name)?;
    }
    editor.unchanged()?;
    Ok(cache.as_ref().map(|index| index.select(selected)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::WINDOW;

    #[test]
    fn thinning_retains_the_first_and_last_search_intervals() -> io::Result<()> {
        let n = 3 * MAX_MARKS * STRIDE + 5;
        let mut index = RowIndex {
            name: "r".to_owned(),
            rows: 0,
            end: n as u64 * 10,
            marks: Vec::new(),
            gap: STRIDE,
        };
        for start in (0..n).step_by(3001) {
            let count = (n - start).min(3001);
            index.append(Shard {
                count,
                marks: (start..start + count)
                    .step_by(STRIDE)
                    .map(|row| row as u64 * 10)
                    .collect(),
            })?;
        }
        assert!(index.marks.len() <= MAX_MARKS);
        assert!(index.gap > STRIDE);
        let selected = vec![n - 1, n / 2, 0, n, usize::MAX];
        let windows = index.select(selected);
        assert_eq!(windows.len(), 3);
        for (window, row) in windows.iter().zip([0, n / 2, n - 1]) {
            assert_eq!(window.first as u64 * 10, window.range.start);
            assert!(window.range.contains(&(row as u64 * 10)));
        }
        Ok(())
    }

    #[test]
    fn simple_summaries_keep_exact_marks_in_long_blocks() -> io::Result<()> {
        for eol in ["\n", "\r\n"] {
            let row = [
                "[[a]]",
                "flag=true",
                "id = 0xFF",
                "s = '[]#'",
                "tags = [\"a\", \"b\"]",
                "d = 2000-01-01",
                "",
                "",
            ]
            .join(eol);
            let count = WINDOW * 3 / row.len() + 1;
            let prefix = "# metadata\n";
            let text = row.repeat(count);
            let shard = simple_shard(text.as_bytes(), prefix.len() as u64, b"[[a]]").unwrap();
            assert_eq!(shard.count, count);
            let marks = (0..count)
                .step_by(STRIDE)
                .map(|i| (prefix.len() + i * row.len()) as u64);
            assert!(marks.eq(shard.marks));
        }
        Ok(())
    }

    #[test]
    fn ambiguous_and_incomplete_lines_require_lexical_scanning() -> io::Result<()> {
        for suffix in [
            "s = \"\"\"\n[[a]]\n\"\"\"\n",
            "s = '''\n[[a]]\n'''\n",
            "s = \"abc\\\"def\"\n",
            "s = \"unterminated\n",
            "s = [1,\n2]\n",
            "s = { a = 0 }\n",
            "s = 1\r \n",
            "s = 1 # trailing\n",
            "s = 1",
            "[[\"a\"]]\ns = 1\n",
            "[a.b]\ns = 1\n",
        ] {
            let text = format!("[[a]]\n{suffix}");
            assert!(
                simple_shard(text.as_bytes(), 0, b"[[a]]").is_none(),
                "{suffix:?}"
            );
        }
        Ok(())
    }
}
