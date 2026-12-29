//! Sparse ordinal lookup for a trailing homogeneous array of tables.
//! Workers prove their own candidate cuts by parsing complete lexical
//! constructs. A cut in a multiline value leaves an unfinished left shard.
//! Never apply speculative locations to the plan before all shards succeed.
use crate::{
    Editor, ReadAt,
    scan::{Event, MAX_NAME, WINDOW},
};
use memchr::{memmem::Finder, memrchr};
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

// Discard simple unselected assignments without creating per-field events.
// A partial construct anywhere retries the shard with the lexical scanner.
fn simple_shard(editor: &Editor<impl ReadAt>, range: Range<u64>, header: &[u8]) -> Option<Shard> {
    let mut shard = Shard {
        count: 0,
        marks: Vec::new(),
        end: range.end,
    };
    let resident = editor.input.as_bytes();
    let mut scratch = Vec::new();
    let mut pos = range.start;
    while pos < range.end {
        let n = (range.end - pos).min(WINDOW as u64) as usize;
        let buf = if let Some(bytes) = resident {
            bytes.get(usize::try_from(pos).ok()?..)?.get(..n)?
        } else {
            scratch.resize(n, 0);
            editor.read_at(pos, &mut scratch).ok()?;
            &scratch
        };
        // Reread the incomplete line in the next window. A missing final
        // newline or a line larger than the window falls back.
        let end = memrchr(b'\n', buf)? + 1;
        let mut tail = &buf[..end];
        while let Some(&b) = tail.first() {
            tail = match b {
                b'[' => {
                    shard.record(pos + (end - tail.len()) as u64);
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
        pos += end as u64;
    }
    (shard.count != 0).then_some(shard)
}

fn summarize(editor: &Editor<impl ReadAt>, range: Range<u64>, header: &str) -> Option<Shard> {
    if let Some(shard) = simple_shard(editor, range.clone(), header.as_bytes()) {
        return Some(shard);
    }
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

/// Return None for layouts that need the general, ordered resolver.
/// Revisit at most one short run per selected row, even across many blocks.
pub(super) fn windows(
    editor: &Editor<impl ReadAt>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn simple_summaries_keep_exact_marks_across_read_windows() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input");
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
            fs::write(&path, format!("{prefix}{}", row.repeat(count)))?;
            let ed = Editor::open(&path)?;
            let shard = simple_shard(&ed, prefix.len() as u64..ed.source_len(), b"[[a]]").unwrap();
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
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input");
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
            fs::write(&path, format!("[[a]]\n{suffix}"))?;
            let ed = Editor::open(&path)?;
            assert!(
                simple_shard(&ed, 0..ed.source_len(), b"[[a]]").is_none(),
                "{suffix:?}"
            );
        }
        Ok(())
    }
}
