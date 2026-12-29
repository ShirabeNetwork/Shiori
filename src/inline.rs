//! Rows written as inline tables in one array, such as `rules = [{ ... }]`.
//!
//! No byte is a safe separator here: a comma or bracket can sit in a string,
//! a comment or a nested value. Each block guesses its first row from the
//! local structure and works from there. A guess only counts if the preceding
//! block, which starts at a proven row, ends at the same position. Other
//! blocks are repeated from there, so the result never depends on a guess.
//!
//! The rows never reach the general parser. It only sees the document with
//! an empty array in their place.
use crate::decode::spanned;
use crate::rows::{RowsError, block::Window};
use crate::value::{Fault, only_trivia};
use crate::{Chunks, Error, Input, Parser, Path, Stats, TomlRow, row::Cursor};
use memchr::memchr;
use rayon::prelude::*;
use serde::{Deserialize, de::Error as _};
use std::{borrow::Cow, ops::Range};
use toml::de::{DeTable, DeValue};

/// Where a pass over the elements of the outer array stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Walk {
    /// After a comma of the outer array.
    Boundary(usize),
    /// At the closing bracket of the outer array.
    Closed(usize),
    /// The input ended first. Holds the start of the unfinished element.
    End(usize),
}

// Byte classes for the structural scanner.
const NESTING: u8 = 1;
const COMMA: u8 = 2;
const NEWLINE: u8 = 4;
const CLASS: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 7 {
        table[b"\"'#[]{}"[i] as usize] = NESTING;
        i += 1;
    }
    table[b',' as usize] = COMMA;
    table[b'\n' as usize] = NEWLINE;
    table
};

/// The next byte of the given classes, or the end.
#[inline]
fn find(bytes: &[u8], at: usize, class: u8) -> usize {
    let plain = |b: &&u8| CLASS[usize::from(**b)] & class == 0;
    at + bytes[at..].iter().take_while(plain).count()
}

fn line_end(bytes: &[u8], at: usize) -> usize {
    memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |n| at + n)
}

fn blanks(bytes: &[u8], at: usize) -> usize {
    let blank = |b: &&u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    at + bytes[at..].iter().take_while(blank).count()
}

/// Skip blanks and comments. The decoder checks their characters.
fn trivia(bytes: &[u8], mut at: usize) -> usize {
    loop {
        at = blanks(bytes, at);
        if bytes.get(at) != Some(&b'#') {
            return at;
        }
        at = line_end(bytes, at);
    }
}

/// Walk from the start of an element to the first boundary at or after
/// `target`. Linear in the distance covered and independent of row types.
fn follow(bytes: &[u8], start: usize, target: usize) -> Walk {
    let (mut at, mut open, mut depth) = (start, start, 0usize);
    loop {
        // Inside a row, commas carry no information.
        let class = if depth == 0 { NESTING | COMMA } else { NESTING };
        at = find(bytes, at, class);
        let Some(&b) = bytes.get(at) else {
            return Walk::End(open);
        };
        match b {
            b'"' | b'\'' => {
                at += crate::quoted::skip(&bytes[at..]);
                continue;
            }
            b'#' => {
                at = line_end(bytes, at);
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' if depth == 0 => return Walk::Closed(at),
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {
                if at + 1 >= target {
                    return Walk::Boundary(at + 1);
                }
                open = at + 1;
            }
        }
        at += 1;
    }
}

/// A key and an equals sign, or an empty table. Rejects most text that only
/// resembles rows, such as JSON in a string.
fn looks_like_row(bytes: &[u8], at: usize) -> bool {
    let at = trivia(bytes, at);
    if bytes.get(at) != Some(&b'{') {
        return false;
    }
    let at = trivia(bytes, at + 1);
    let end = match bytes.get(at) {
        Some(b'}') => return true,
        Some(b'"' | b'\'') => at + crate::quoted::skip(&bytes[at..]),
        Some(_) => {
            let bare = |b: &&u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
            at + bytes[at..].iter().take_while(bare).count()
        }
        None => return false,
    };
    end > at && matches!(bytes.get(blanks(bytes, end)), Some(b'=' | b'.'))
}

/// First position in `range` after a comma that seems to separate two rows.
fn candidate(bytes: &[u8], range: Range<usize>) -> Option<usize> {
    // `},` with the comma just before the range is the earliest match.
    let mut at = range.start.saturating_sub(2);
    while let Some(n) = memchr(b'}', bytes.get(at..range.end)?) {
        at += n + 1;
        let start = blanks(bytes, at) + 1;
        if bytes.get(start - 1) == Some(&b',')
            && range.contains(&start)
            && looks_like_row(bytes, start)
        {
            return Some(start);
        }
    }
    None
}

/// Whether the bracket at `at` belongs to an array inside a row. The outer
/// array cannot be followed by the punctuation of an enclosing value.
fn inner_close(bytes: &[u8], at: usize) -> bool {
    matches!(bytes.get(trivia(bytes, at + 1)), Some(b',' | b'}' | b']'))
}

/// Find the first row in a block without knowing the nesting at its start,
/// and walk on to `target`. Rows can contain arrays of tables, so a candidate
/// may be too deep. Then a bracket closes something that was not opened here,
/// and the first comma one level up takes the place of the candidate.
fn guess(bytes: &[u8], range: Range<usize>, target: usize) -> Option<(usize, Walk)> {
    const ATTEMPTS: usize = 4;
    let mut from = range.start;
    'candidates: for _ in 0..ATTEMPTS {
        let first = candidate(bytes, from..range.end)?;
        let (mut at, mut depth, mut open) = (first, 0usize, first);
        let mut start = Some(first);
        let mut moved_out = false;
        loop {
            at = if depth == 0 {
                blanks(bytes, at)
            } else {
                find(bytes, at, NESTING)
            };
            let Some(&b) = bytes.get(at) else {
                return Some((start?, Walk::End(open)));
            };
            match b {
                b'#' => {
                    at = line_end(bytes, at);
                    continue;
                }
                b'{' => depth += 1,
                b'[' | b'"' | b'\'' if depth > 0 => {
                    if b != b'[' {
                        at += crate::quoted::skip(&bytes[at..]);
                        continue;
                    }
                    depth += 1;
                }
                b']' | b'}' if depth > 0 => depth -= 1,
                b']' if !inner_close(bytes, at) => return Some((start?, Walk::Closed(at))),
                b']' | b'}' => (start, moved_out) = (None, true),
                b',' if start.is_some() && at + 1 >= target => {
                    return Some((start?, Walk::Boundary(at + 1)));
                }
                b',' => {
                    open = at + 1;
                    if start.is_none() {
                        if open >= range.end {
                            return None;
                        }
                        start = Some(open);
                    }
                }
                // Rows are not adjacent to anything else. Either the
                // candidate was inside a string, or this is a table.
                _ if !moved_out => {
                    from = first + 1;
                    continue 'candidates;
                }
                _ => {
                    start = None;
                    match b {
                        b'"' | b'\'' => at += crate::quoted::skip(&bytes[at..]),
                        b'[' => {
                            depth += 1;
                            at += 1;
                        }
                        _ => at = find(bytes, at, NESTING | COMMA),
                    }
                    continue;
                }
            }
            at += 1;
        }
    }
    None
}

/// Process `bytes[from..]` in blocks and join them in source order.
///
/// `guess(range, target, reach)` starts anywhere in `range`, and
/// `prove(start, target, reach)` at a known element. Both continue to the
/// first boundary at or after `target`, and return `None` if that is not
/// before `reach`. The reach keeps a wrong guess from covering the whole
/// input. With all of it in reach, `prove` always returns a result.
fn stitch<R: Send>(
    length: usize,
    from: usize,
    block: usize,
    guess: impl Fn(Range<usize>, usize, usize) -> Option<(usize, Walk, R)> + Sync,
    prove: impl Fn(usize, usize, usize) -> Option<(Walk, R)> + Sync,
) -> Vec<(usize, Walk, R)> {
    let len = length - from;
    let count = (len / block).clamp(1, 65_536);
    let nominal = |i: usize| from + i * (len / count) + i.min(len % count);
    // The final block looks for a boundary past the end, which never exists.
    let target = |i: usize| nominal(i + 1) + usize::from(i + 1 == count);
    let run = |i: usize| {
        let reach = nominal((i + 4).min(count));
        if i == 0 {
            let (walk, result) = prove(from, target(0), reach)?;
            return Some((from, walk, result));
        }
        guess(nominal(i)..nominal(i + 1), target(i), reach)
    };
    let blocks: Vec<_> = if count == 1 {
        vec![run(0)]
    } else {
        (0..count).into_par_iter().map(run).collect()
    };
    let mut joined = Vec::with_capacity(count);
    let mut at = from;
    for (i, block) in blocks.into_iter().enumerate() {
        // A long row can cover several blocks.
        if at >= target(i) {
            continue;
        }
        let block = block
            .filter(|(start, ..)| *start == at)
            .or_else(|| prove(at, target(i), length).map(|(walk, result)| (at, walk, result)));
        let Some(block) = block else { break };
        let walk = block.1;
        joined.push(block);
        let Walk::Boundary(next) = walk else { break };
        at = next;
    }
    joined
}

/// Proven blocks. The first row of each is a real one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Cuts {
    pub starts: Vec<usize>,
    /// After the closing bracket, the last boundary of a window that ends
    /// inside the array, or the end of an unclosed document.
    pub end: usize,
    pub closed: bool,
}

/// Divide the elements that begin at `from` before any of them is decoded.
pub(crate) fn cuts(bytes: &[u8], from: usize, last: bool, block: usize) -> Cuts {
    let blocks = stitch(
        bytes.len(),
        from,
        block,
        |range, target, reach| {
            let (start, walk) = guess(&bytes[..reach], range, target)?;
            let cut_short = matches!(walk, Walk::End(_)) && reach < bytes.len();
            (!cut_short).then_some((start, walk, ()))
        },
        |start, target, reach| match follow(&bytes[..reach], start, target) {
            Walk::End(_) if reach < bytes.len() => None,
            walk => Some((walk, ())),
        },
    );
    let mut starts: Vec<_> = blocks.iter().map(|b| b.0).collect();
    let (end, closed) = match blocks.last().map(|b| b.1) {
        Some(Walk::Closed(at)) => (at + 1, true),
        Some(Walk::End(open)) if !last => (open, false),
        _ => (bytes.len(), false),
    };
    if !last && starts.last() == Some(&end) {
        starts.pop();
    }
    Cuts {
        starts,
        end,
        closed,
    }
}

/// The table path and key of the array.
pub(crate) struct Target(Vec<String>);

impl Target {
    /// Bare keys separated by dots, such as `Rule.rules`.
    pub fn parse(path: &str) -> Result<Self, RowsError> {
        if !path.split('.').all(crate::decode::bare) {
            return Err(RowsError::layout(
                0,
                "the array path must consist of bare keys separated by dots",
            ));
        }
        Ok(Self(path.split('.').map(str::to_owned).collect()))
    }

    /// Position of the first element. Follows headers and keys over the text
    /// before the array, so the same key in another table or in a string is
    /// not a match. `metadata` checks the result with the full grammar.
    pub fn locate(&self, bytes: &[u8]) -> Option<usize> {
        let mut at = if bytes.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        // How much of the path the current table covers.
        let mut table = Some(0);
        loop {
            at = trivia(bytes, at);
            if *bytes.get(at)? == b'[' {
                let array = bytes.get(at + 1) == Some(&b'[');
                let (path, end) = self.follow_key(bytes, at + 1 + usize::from(array), Some(0))?;
                table = path.filter(|_| !array);
                at = end;
            } else {
                let (path, end) = self.follow_key(bytes, at, table)?;
                at = end;
                if path == Some(self.0.len()) {
                    let value = blanks(bytes, at + 1);
                    let found = bytes.get(at) == Some(&b'=') && bytes.get(value) == Some(&b'[');
                    return found.then_some(value + 1);
                }
            }
            at = skip_line(bytes, at);
        }
    }

    /// Continue the path at `matched` with a possibly dotted key. Returns
    /// the covered length, or `None` elsewhere, and the end of the key.
    fn follow_key(
        &self,
        bytes: &[u8],
        mut at: usize,
        mut matched: Option<usize>,
    ) -> Option<(Option<usize>, usize)> {
        let horizontal = |at: usize| {
            let blank = |b: &&u8| matches!(b, b' ' | b'\t');
            Some(at + bytes.get(at..)?.iter().take_while(blank).count())
        };
        loop {
            at = horizontal(at)?;
            let n = match bytes.get(at)? {
                b'"' | b'\'' => crate::quoted::skip(&bytes[at..]),
                _ => {
                    let bare = |b: &&u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
                    bytes[at..].iter().take_while(bare).count()
                }
            };
            let raw = std::str::from_utf8(&bytes[at..at + n]).ok()?;
            let key = match raw.as_bytes().first()? {
                b'"' | b'\'' => crate::quoted::decode(raw)?.0,
                _ => Cow::Borrowed(raw),
            };
            matched = matched
                .filter(|&i| self.0.get(i).is_some_and(|k| *k == key))
                .map(|i| i + 1);
            at = horizontal(at + n)?;
            if bytes.get(at) != Some(&b'.') {
                return Some((matched, at));
            }
            at += 1;
        }
    }

    /// Remove the array from a parsed document.
    pub fn take<'a>(&self, mut table: &mut DeTable<'a>) -> Option<toml::Spanned<DeValue<'a>>> {
        let (last, path) = self.0.split_last()?;
        for key in path {
            table = match table.get_mut(key.as_str())?.get_mut() {
                DeValue::Table(table) => table,
                _ => return None,
            };
        }
        table.remove(last.as_str())
    }

    /// Parse everything except the rows. `hole` covers the array with its
    /// brackets. An empty array takes its place, so duplicate keys, later
    /// tables and the context of the array are checked as in the original.
    pub fn metadata<'a>(
        &self,
        input: Input<'a>,
        hole: Range<usize>,
    ) -> Result<DeTable<'a>, RowsError> {
        let window = Window::whole(input);
        let skeleton = Skeleton {
            before: window.text(0..hole.start)?,
            after: window.text(hole.end..input.bytes().len())?,
            hole,
        };
        let text = [skeleton.before, "[]", skeleton.after].concat();
        let table = DeTable::parse(&text).map_err(|error| {
            let at = error.span().map_or(0, |span| skeleton.original(span.start));
            located(at, error.message())
        })?;
        let mut path = Some(table.get_ref());
        let mut value = None;
        for key in &self.0 {
            value = path.and_then(|table| table.get(key.as_str()));
            path = value.and_then(|value| value.get_ref().as_table());
        }
        if value.is_none_or(|v| !v.get_ref().is_array() || v.span().start != skeleton.hole.start) {
            return Err(RowsError::layout(
                skeleton.hole.start as u64,
                "the array is not in the requested table",
            ));
        }
        skeleton.table(table.into_inner())
    }
}

pub(crate) fn skip_line(bytes: &[u8], mut at: usize) -> usize {
    let mut depth = 0usize;
    loop {
        let class = if depth == 0 {
            NESTING | NEWLINE
        } else {
            NESTING
        };
        at = find(bytes, at, class);
        match bytes.get(at) {
            None => return at,
            Some(b'"' | b'\'') => {
                at += crate::quoted::skip(&bytes[at..]);
                continue;
            }
            Some(b'#') => {
                at = line_end(bytes, at);
                continue;
            }
            Some(b'[' | b'{') => depth += 1,
            Some(b'\n') => return at + 1,
            Some(_) => depth = depth.saturating_sub(1),
        }
        at += 1;
    }
}

/// A document whose array was replaced by `[]`. Parsed values are moved back
/// to the original, so that they can borrow from it and have real offsets.
struct Skeleton<'a> {
    before: &'a str,
    after: &'a str,
    hole: Range<usize>,
}

impl<'a> Skeleton<'a> {
    fn original(&self, at: usize) -> usize {
        if at < self.hole.start + 2 {
            at
        } else {
            at - 2 - self.hole.start + self.hole.end
        }
    }

    fn span(&self, span: Range<usize>) -> Range<usize> {
        // A span that ends where the array begins stays in front of it.
        let end = if span.end <= self.hole.start {
            span.end
        } else {
            self.original(span.end)
        };
        self.original(span.start)..end
    }

    fn text(&self, span: Range<usize>) -> &'a str {
        let text = if span.start < self.hole.start {
            self.before.get(span)
        } else {
            let shift = self.hole.start + 2;
            self.after
                .get(span.start.saturating_sub(shift)..span.end.saturating_sub(shift))
        };
        text.unwrap_or_default()
    }

    fn table(&self, table: DeTable<'_>) -> Result<DeTable<'a>, RowsError> {
        let mut out = DeTable::new();
        for (key, value) in table {
            let raw = self.text(key.span());
            let name = if raw == key.get_ref() {
                Cow::Borrowed(raw)
            } else if let Some((name, _)) = crate::quoted::decode(raw)
                && name == *key.get_ref()
            {
                name
            } else {
                Cow::Owned(key.get_ref().clone().into_owned())
            };
            let key = toml::Spanned::new(self.span(key.span()), name);
            out.insert(key, self.value(value)?);
        }
        Ok(out)
    }

    fn value(
        &self,
        value: toml::Spanned<DeValue<'_>>,
    ) -> Result<toml::Spanned<DeValue<'a>>, RowsError> {
        let span = value.span();
        let value = match value.into_inner() {
            DeValue::Boolean(value) => DeValue::Boolean(value),
            DeValue::Datetime(value) => DeValue::Datetime(value),
            DeValue::Array(items) => DeValue::Array(
                items
                    .into_iter()
                    .map(|item| self.value(item))
                    .collect::<Result<_, _>>()?,
            ),
            DeValue::Table(table) => DeValue::Table(self.table(table)?),
            // One scalar from the metadata, already known to be valid.
            DeValue::String(_) | DeValue::Integer(_) | DeValue::Float(_) => {
                DeValue::parse(self.text(span.clone()))
                    .map_err(|error| located(self.original(span.start), error.message()))?
                    .into_inner()
            }
        };
        Ok(toml::Spanned::new(self.span(span), value))
    }
}

/// An error at a position of the original document.
fn located(at: usize, message: impl std::fmt::Display) -> RowsError {
    RowsError::Toml {
        offset: at as u64,
        error: spanned(at, message),
    }
}

/// Decode the elements that begin in `range`, in source order. Rows before
/// an error have been delivered, none after it.
///
/// `limit` is how far an element that crosses the end of the range can be
/// followed. `complete` means that nothing comes after it, so an unfinished
/// element is an error there instead of `Walk::End`.
pub(crate) fn rows<'a, T>(
    window: &Window<'a>,
    range: Range<usize>,
    limit: usize,
    complete: bool,
    read: impl Fn(&mut Cursor<'a>) -> Result<T, Fault>,
    mut deliver: impl FnMut(T) -> Result<(), RowsError>,
) -> Result<Walk, RowsError> {
    let bytes = window.bytes();
    let target = range.end;
    let mut at = range.start;
    while at < target {
        let text = window.valid(at..target.min(limit));
        let end = at + text.len();
        let mut cursor = Cursor::new(text);
        let fault = loop {
            match element(&mut cursor, &read) {
                Ok(Some((row, closed))) => {
                    at = end - cursor.remaining();
                    deliver(row)?;
                    if closed {
                        return Ok(Walk::Closed(at - 1));
                    }
                    if at >= target {
                        return Ok(Walk::Boundary(at));
                    }
                }
                Ok(None) => return Ok(Walk::Closed(end - cursor.remaining() - 1)),
                Err(fault) => break fault,
            }
        };
        // The text may only have ended inside this element. Decode it once
        // more with all of its text.
        let stop = match follow(&bytes[..limit], at, at + 1) {
            Walk::Boundary(stop) => stop,
            Walk::Closed(stop) => stop + 1,
            Walk::End(_) if complete => limit,
            Walk::End(_) => return Ok(Walk::End(at)),
        };
        let locate = |end: usize, fault: &Fault| {
            let offset = window.base + (end - fault.remaining()) as u64;
            RowsError::Toml {
                offset,
                error: spanned(offset as usize, fault.message()),
            }
        };
        if stop <= end {
            return Err(locate(end, &fault));
        }
        let mut cursor = Cursor::new(window.text(at..stop)?);
        match element(&mut cursor, &read) {
            Ok(Some((row, closed))) => {
                at = stop - cursor.remaining();
                deliver(row)?;
                if closed {
                    return Ok(Walk::Closed(at - 1));
                }
            }
            Ok(None) => return Ok(Walk::Closed(stop - cursor.remaining() - 1)),
            Err(fault) => return Err(locate(stop, &fault)),
        }
    }
    Ok(Walk::Boundary(at))
}

/// One row and the comma or closing bracket after it, or only the bracket.
/// On an error, the cursor stays in front of the row.
#[inline]
fn element<'a, T>(
    cursor: &mut Cursor<'a>,
    read: &impl Fn(&mut Cursor<'a>) -> Result<T, Fault>,
) -> Result<Option<(T, bool)>, Fault> {
    let mut c = *cursor;
    c.gap()?;
    if c.punct(b']') {
        *cursor = c;
        return Ok(None);
    }
    if c.done() {
        return Err(c.fault("unclosed array, expected `]`"));
    }
    let row = read(&mut c)?;
    c.gap()?;
    let closed = !c.punct(b',');
    if closed && !c.punct(b']') {
        return Err(c.fault("expected `,` or `]` after a row"));
    }
    *cursor = c;
    Ok(Some((row, closed)))
}

/// Check the text after the array in a window. Returns how much of it was
/// complete, which excludes an unfinished line unless the document ends.
pub(crate) fn trailing(window: &Window<'_>, from: usize) -> Result<usize, RowsError> {
    let bytes = window.bytes();
    let end = if window.last {
        bytes.len()
    } else {
        memchr::memrchr(b'\n', &bytes[from..]).map_or(from, |n| from + n + 1)
    };
    if !only_trivia(window.text(from..end)?) {
        return Err(RowsError::layout(
            window.base + from as u64,
            "only blanks and comments can follow the row array of a stream",
        ));
    }
    Ok(end)
}

pub(crate) const NOT_FOUND: &str = "found no `key = [` for the requested array";

/// A struct on the path to an inline array. The outermost one is the root.
pub trait InlineRows<'de>: Deserialize<'de> {
    type Row: TomlRow<'de>;
    fn path(keys: &mut Vec<&'static str>);
    /// Store the rows. The struct was deserialized with an empty array.
    fn fill(&mut self, rows: Chunks<Self::Row>);
}

impl<'de, T: InlineRows<'de>> InlineRows<'de> for Option<T> {
    type Row = T::Row;
    fn path(keys: &mut Vec<&'static str>) {
        T::path(keys);
    }
    fn fill(&mut self, rows: Chunks<Self::Row>) {
        if let Some(section) = self {
            section.fill(rows);
        }
    }
}

/// Decode a document with one inline array. Blocks are decoded from guessed
/// starts right away: a decoded block also shows where the next one begins.
pub fn inline<'a, D: InlineRows<'a>>(
    input: Input<'a>,
    parser: Parser,
) -> Result<(D, Stats), Error> {
    const {
        assert!(
            D::Row::DIRECT,
            "an inline array needs a row with a generated decoder, without #[parallel(serde)]"
        )
    };
    let mut keys = Vec::new();
    D::path(&mut keys);
    let target = Target(keys.into_iter().map(str::to_owned).collect());
    let (mut doc, chunks, stats) =
        decode::<D, _, true>(input, parser, &target, D::Row::read_inline)
            .map_err(document_error)?;
    doc.fill(chunks);
    Ok((doc, stats))
}

pub fn array<'a, D: Deserialize<'a>, T: crate::row::Field<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'static str,
) -> Result<(D, Chunks<T>, Stats), Error> {
    let target = Target(vec![name.to_owned()]);
    decode::<D, _, false>(input, parser, &target, T::take).map_err(document_error)
}

fn document_error(error: RowsError) -> Error {
    match error {
        RowsError::Toml { error, .. } => error,
        RowsError::Layout { offset, message } => spanned(offset as usize, message),
        other => Error::custom(other),
    }
}

// Decode and establish the next boundary in the same pass. Scalar arrays
// can speculate at any comma. For tables prefer a closing brace and comma.
fn decode<'a, D: Deserialize<'a>, T: Send, const TABLES: bool>(
    input: Input<'a>,
    parser: Parser,
    target: &Target,
    read: impl Fn(&mut Cursor<'a>) -> Result<T, Fault> + Sync,
) -> Result<(D, Chunks<T>, Stats), RowsError> {
    let bytes = input.bytes();
    let window = Window::whole(input);
    let from = target
        .locate(bytes)
        .ok_or_else(|| RowsError::layout(0, NOT_FOUND))?;
    let block = |start: usize, target: usize, reach: usize| {
        let mut out = Vec::with_capacity((target.saturating_sub(start) / 128).min(8192));
        let walk = rows(
            &window,
            start..target,
            reach,
            reach == bytes.len(),
            &read,
            |row| {
                out.push(row);
                Ok(())
            },
        )?;
        Ok((walk, out))
    };
    type Decoded<T> = (usize, Walk, Result<Vec<T>, RowsError>);
    let blocks: Vec<Decoded<T>> = stitch(
        bytes.len(),
        from,
        parser.block_bytes,
        |range, target, reach| {
            // A nested table rarely decodes as a row. Only look at the
            // surrounding structure if the first candidate does not work.
            let first = if TABLES {
                candidate(&bytes[..reach], range.clone())?
            } else {
                range.start + memchr(b',', &bytes[range.start - 1..range.end - 1])?
            };
            match block(first, target, reach) {
                Ok((walk @ Walk::Boundary(_), rows)) => return Some((first, walk, Ok(rows))),
                Ok((walk @ Walk::Closed(at), rows)) if !inner_close(bytes, at) => {
                    return Some((first, walk, Ok(rows)));
                }
                _ => {}
            }
            if !TABLES {
                return None;
            }
            let (start, _) = guess(&bytes[..reach], range, target)?;
            match block(start, target, reach) {
                Ok((Walk::End(_), _)) | Err(_) => None,
                Ok((walk, rows)) => Some((start, walk, Ok(rows))),
            }
        },
        |start, target, reach| match block(start, target, reach) {
            Ok((Walk::End(_), _)) => None,
            Ok((walk, rows)) => Some((walk, Ok(rows))),
            Err(error) => Some((Walk::End(start), Err(error))),
        },
    );
    let mut chunks = Vec::with_capacity(blocks.len());
    let mut end = None;
    for (_, walk, rows) in blocks {
        chunks.push(rows?);
        if let Walk::Closed(at) = walk {
            end = Some(at + 1);
        }
    }
    let end = end.ok_or_else(|| located(bytes.len(), "unclosed array, expected `]`"))?;
    let table = target.metadata(input, from - 1..end)?;
    let table = toml::Spanned::new(0..bytes.len(), table);
    let doc = D::deserialize(toml::Deserializer::from(table)).map_err(|error| RowsError::Toml {
        offset: error.span().map_or(0, |span| span.start as u64),
        error,
    })?;
    let stats = Stats {
        path: Path::Direct,
        blocks: chunks.len(),
        general_blocks: 0,
    };
    Ok((doc, Chunks(chunks), stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RowsError, TomlDecode, TomlRow};
    use std::cell::Cell;
    use toml::{Spanned, Value};

    #[derive(Debug, PartialEq, Deserialize, TomlRow)]
    struct Port<'a> {
        n: u16,
        name: Option<&'a str>,
        #[serde(default)]
        children: Vec<Port<'a>>,
    }

    #[derive(Debug, PartialEq, Deserialize, TomlRow)]
    struct Rule<'a> {
        id: i64,
        #[serde(borrow)]
        text: Cow<'a, str>,
        #[serde(borrow, default)]
        ports: Vec<Port<'a>>,
        weight: Option<f64>,
    }

    #[derive(Debug, PartialEq, Deserialize, TomlDecode)]
    struct Doc<'a> {
        title: Option<&'a str>,
        #[serde(rename = "Rule", borrow)]
        #[parallel(section)]
        rule: Option<Section<'a>>,
        #[serde(borrow, default)]
        other: Vec<Port<'a>>,
        size: Option<Spanned<i64>>,
    }

    #[derive(Debug, PartialEq, Deserialize, TomlDecode)]
    struct Section<'a> {
        version: Option<Spanned<u8>>,
        #[serde(borrow)]
        #[parallel(inline)]
        rules: Vec<Rule<'a>>,
        note: Option<&'a str>,
        limits: Option<toml::Table>,
    }

    /// Rows whose nesting, strings and comments all suggest wrong starts.
    const ROWS: [&str; 9] = [
        "{ id = 1, text = 'plain' }",
        "{ id = 2, text = 'n', ports = [{ n = 1 }, { n = 2, name = 'x' }, { n = 3 }], weight = 1.5 }",
        "{ id = 3, text = \"}, { id = 9, text = 'fake' }, {\" }",
        "{ id = 4, text = '{\"a\":{},\"b\":[{\"c\":1},{\"d\":2}]}' }",
        "{\r\n  id = 5, # }, { id = 1 }\r\n  text = '''\n}, { id = 1, text = \"\n''',\r\n}",
        "{ weight = 1e3, text = \"\\\\\\\"}, {\", id = 0x6 }",
        "{ id = 7, text = 'u', extra = [[{ a.b = 1, a.c = 2 }, { a = 1 }], []], 'q k' = { } }",
        "{ id = 8, text = 't', ports = [{ n = 1, children = [{ n = 1 }, { n = 2 }] }, { n = 2 }] }",
        "{ id = 9, text = \"\"\"雪\\\n  \\\"\"\"\\\"}, {\"\"\"\"\" }",
    ];

    fn random(seed: &mut u64, below: usize) -> usize {
        *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (*seed >> 33) as usize % below
    }

    fn array(seed: &mut u64, rows: usize) -> String {
        let mut text = "[".to_owned();
        for i in 0..rows {
            if i != 0 {
                text +=
                    [",", ", ", " ,\n", ",\r\n  ", ", # }, { a = 1 }\n", "\n, "][random(seed, 6)];
            }
            text += ROWS[random(seed, ROWS.len())];
        }
        text + ["]", ",]", " # ]\n]", "\n,\n]"][random(seed, 4)]
    }

    fn boundaries(bytes: &[u8]) -> (Vec<usize>, Walk) {
        let (mut found, mut at) = (vec![1], 1);
        loop {
            match follow(bytes, 1, at + 1) {
                Walk::Boundary(next) => at = next,
                end => return (found, end),
            }
            found.push(at);
        }
    }

    // Independent of the number and position of the blocks, and of whether
    // the guesses were right.
    #[test]
    fn cuts_agree_with_one_sequential_walk() {
        let mut seed = 5;
        for _ in 0..20 {
            let text = array(&mut seed, 40) + "\nx = [{ a = 1 }, { a = 2 }]\n";
            for len in [text.len(), 700, 701, 702, 703, 1500] {
                let bytes = &text.as_bytes()[..len.min(text.len())];
                let (real, end) = boundaries(bytes);
                for block in (1..90).chain([400, 1 << 20]) {
                    for last in [false, true] {
                        let cuts = cuts(bytes, 1, last, block);
                        assert!(cuts.starts.iter().all(|at| real.contains(at)), "{block}");
                        assert!(cuts.starts.is_sorted_by(|a, b| a < b));
                        assert_eq!(cuts.closed, matches!(end, Walk::Closed(_)));
                        assert_eq!(
                            cuts.end,
                            match end {
                                Walk::Closed(at) => at + 1,
                                Walk::End(open) if !last => open,
                                _ => bytes.len(),
                            }
                        );
                    }
                }
            }
        }
    }

    // Repairs are sequential, so ordinary data must not need them. That
    // includes nested arrays of tables, JSON in strings and comments. Strings
    // full of inline rows are not ordinary, and may cost some repairs.
    #[test]
    fn guesses_find_the_real_rows() {
        let plain = [ROWS[0], ROWS[1], ROWS[3], ROWS[6], ROWS[7]];
        for (separator, rows, percent) in [
            (", ", &plain[..], 99),
            (",", &plain, 99),
            (",\n", &plain, 99),
            (", # x\n", &plain, 99),
            (",\n", &ROWS, 80),
        ] {
            let text = format!("[{}]\n", rows.join(separator));
            let text = format!("[{}]\n", vec![&text[1..text.len() - 2]; 40].join(separator));
            let bytes = text.as_bytes();
            let (real, _) = boundaries(bytes);
            let (mut hits, mut tries) = (0, 0);
            for lo in (100..bytes.len() - 3000).step_by(7) {
                let want = *real.iter().find(|at| **at >= lo).unwrap();
                let target = lo + 2000;
                let got = guess(&bytes[..(lo + 6000).min(bytes.len())], lo..target, target);
                tries += 1;
                if let Some((start, walk)) = got
                    && start == want
                {
                    assert_eq!(walk, follow(bytes, start, target));
                    hits += 1;
                }
            }
            assert!(
                hits * 100 >= tries * percent,
                "{hits} of {tries}, {separator:?}"
            );
        }
    }

    #[test]
    fn wrong_guesses_do_not_scan_the_rest_of_the_input() {
        let row = "{ s = '''}, { a = 1 }, { b = [[ ''' },";
        let text = format!("[{}]", row.repeat((1 << 20) / row.len()));
        let start = std::time::Instant::now();
        let cuts = cuts(text.as_bytes(), 1, true, 40);
        assert!(cuts.closed && cuts.starts.len() > 20_000);
        assert!(cuts.starts.iter().all(|at| (at - 1) % row.len() == 0));
        // Quadratic work would take minutes.
        assert!(start.elapsed().as_secs() < 20);
    }

    fn compare(text: &[u8], block: usize) {
        let want = toml::from_slice::<Doc>(text);
        let got = Parser::default()
            .block_bytes(block)
            .parse_slice::<Doc>(text);
        let show = String::from_utf8_lossy(text);
        match (want, got) {
            (Ok(want), Ok((got, stats))) => {
                assert_eq!(want, got, "block {block}: {show}");
                assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
            }
            (Err(_), Err(_)) => {}
            // The path to the array is a requirement of the plan.
            (Ok(_), Err(error)) if error.message() == NOT_FOUND => {}
            (want, got) => panic!("block {block}: {want:?}\n{got:?}\n{show}"),
        }
    }

    #[test]
    fn documents_and_single_byte_changes_match_the_reference() {
        let mut seed = 11;
        let heads = [
            "title = 'a'\n[Rule]\nversion = 3\nrules = ",
            "\u{feff}title = '''\n[Rule]\nrules = [{ id = 0 }]\n'''\r\n[skip]\nrules = [1]\n[ 'Rule' ]\n\"rules\"= ",
            "size = 5\nother = [{ n = 1 }, { n = 2 }]\nRule.note = 'x'\nRule . rules = ",
        ];
        let tails = [
            "",
            " # ]\n\n",
            "\nnote = 'after'\nversion = 7\n[Rule.limits]\nx = [{ a = 1 }, { a = 2 }]\n",
            "\n[[other]]\nn = 5\n",
        ];
        for i in 0..4000 {
            let mut text = heads[random(&mut seed, 3)].to_owned();
            let from = text.len();
            let rows = random(&mut seed, 12);
            text += &array(&mut seed, rows);
            text += tails[random(&mut seed, 4)];
            let mut bytes = text.into_bytes();
            compare(&bytes, 1 + random(&mut seed, 300));
            for _ in 0..4 * usize::from(i % 4 == 0) {
                let at = from + random(&mut seed, bytes.len() - from);
                let new = b" \n\r\t,.=#'\"[]{}\\_0e\x00\xff"[random(&mut seed, 20)];
                let old = std::mem::replace(&mut bytes[at], new);
                compare(&bytes, 1 + random(&mut seed, 300));
                bytes[at] = old;
            }
        }
    }

    #[test]
    fn metadata_borrows_and_keeps_offsets_after_the_array() {
        let text = "title = 'a'\n[Rule]\nrules = [{ id = 1, text = 'x' }]\nnote = 'after'\nversion = 0x7 # y\n";
        let (doc, _) = Parser::default().parse_str::<Doc>(text).unwrap();
        let rule = doc.rule.unwrap();
        let range = text.as_bytes().as_ptr_range();
        assert!(range.contains(&rule.note.unwrap().as_ptr()));
        assert!(range.contains(&doc.title.unwrap().as_ptr()));
        assert!(matches!(rule.rules[0].text, Cow::Borrowed("x")));
        let version = rule.version.unwrap();
        assert_eq!((&text[version.span()], *version.get_ref()), ("0x7", 7));

        #[derive(Deserialize)]
        struct Meta<'a> {
            title: &'a str,
            #[serde(rename = "Rule")]
            rule: toml::Table,
        }
        let rows = Parser::default().inline_rows::<Rule>("Rule.rules", text);
        let (meta, rows) = rows.metadata::<Meta>().unwrap();
        assert_eq!(meta.title, "a");
        assert_eq!(meta.rule["note"], Value::from("after"));
        assert!(!meta.rule.contains_key("rules"));
        assert_eq!(rows.count().unwrap(), 1);
    }

    #[test]
    fn errors_name_the_problem_and_its_position() {
        let good = "{ id = 1, text = 'x' },\n".repeat(50);
        for (bad, at, message) in [
            ("{ id = 'x', text = '' }", "'x'", "found a string"),
            ("{ id = 1, text = 'x', id = 2 }", "= 2", "duplicate key"),
            ("{ id = 1 }", "{", "missing field `text`"),
            ("{ id = 1, text = \"\\q\" }", "\"\\q", "invalid escape"),
            (
                "{ id = 1, text = 'x', a = 1, a = 2 }",
                "= 2",
                "duplicate key",
            ),
            ("{ id = 1, text = 'x', a = 1__0 }", "1__0", "invalid value"),
            ("{ id.x = 1, text = 'x' }", ".x", "continues with a dot"),
            (
                "{ id = 1, text = 'x', ports = [{ n = -1 }] }",
                "-1",
                "in `n` in `ports`",
            ),
            ("{ id = 1 text = 'x' }", "text", "expected `,` or `}`"),
            ("5", "5", "expected an inline table"),
            ("{ id = 1, text = 'x' } 5", "5", "after a row"),
        ] {
            let text = format!("[Rule]\nrules = [\n{good}{bad},\n{good}]\n");
            let row = text.find(bad).unwrap();
            let offset = row + bad.rfind(at).unwrap();
            for block in [1, 40, 1 << 20] {
                let parser = Parser::default().block_bytes(block);
                let error = parser.parse_str::<Doc>(&text).unwrap_err();
                assert!(error.message().contains(message), "{bad}: {error}");
                assert_eq!(error.span(), Some(offset..offset), "{bad}: {error}");
                let delivered = Cell::new(0);
                let count = || delivered.set(delivered.get() + 1);
                for result in [
                    parser
                        .inline_rows::<Rule>("Rule.rules", &text)
                        .for_each_ordered(|_, _| count()),
                    parser
                        .inline_stream::<Rule>("Rule.rules", text.as_bytes())
                        .batch_bytes(200)
                        .for_each_ordered(|_, _| count()),
                ] {
                    let Err(RowsError::Toml { offset: got, error }) = result else {
                        panic!("{bad}: {result:?}");
                    };
                    assert_eq!(got, offset as u64, "{bad}: {error}");
                    assert!(error.message().contains(message));
                }
                // Both stopped at the error, after every row before it.
                assert_eq!(delivered.get(), 100);
            }
        }
    }

    #[test]
    fn only_the_requested_array_is_used() {
        for text in [
            "",
            "rules = [{ n = 1 }]",
            "[Rule]\nrules = 1",
            "[Rule]\n[Other]\nrules = [{ n = 1 }]",
            "[Rule.sub]\nrules = [{ n = 1 }]",
            "[[Rule]]\nrules = [{ n = 1 }]",
            "Rule = { rules = [{ n = 1 }] }",
            "s = '''\n[Rule]\nrules = [{ n = 1 }]\n'''",
        ] {
            for count in [
                Parser::default()
                    .inline_rows::<Port>("Rule.rules", text)
                    .count(),
                Parser::default()
                    .inline_stream::<Port>("Rule.rules", text.as_bytes())
                    .count(),
            ] {
                assert!(matches!(count, Err(RowsError::Layout { .. })), "{text}");
            }
        }
        for (path, text) in [
            ("rules", "rules = [{ n = 1 }]"),
            (
                "a.b.rules",
                "[a.b]\n[a.b.c]\n[z]\n[a]\nb.rules = [{ n = 1 }]",
            ),
            ("a.b.rules", "a.\"\\u0062\" . 'rules' = [ # [\n{ n = 1 }]"),
        ] {
            let count = Parser::default().inline_rows::<Port>(path, text).count();
            // The second one redefines `a.b`, which only the grammar notices.
            assert_eq!(count.is_ok(), !text.starts_with("[a.b]"), "{text}");
            if let Ok(count) = count {
                assert_eq!(count, 1);
            }
        }
        for path in ["", ".", "a..b", "a b"] {
            let count = Parser::default().inline_rows::<Port>(path, "").count();
            assert!(matches!(count, Err(RowsError::Layout { .. })));
        }
    }

    // A stream cannot offer the text after the rows, so it must not accept
    // and drop it.
    #[test]
    fn a_stream_checks_everything_after_the_array() {
        let rows = "{ n = 1 },".repeat(30);
        let comments = "# comment ]\n  \r\n".repeat(80);
        for (tail, valid) in [
            ("", true),
            (comments.as_str(), true),
            ("# \u{1}", false),
            ("\nx = 1", false),
            (&format!("{comments}x = 1"), false),
            ("]", false),
        ] {
            let text = format!("[Rule]\nrules = [{rows}]{tail}");
            for batch in [60, 64, 90, 311, 1 << 20] {
                let mut seen = 0;
                let result = Parser::default()
                    .block_bytes(16)
                    .inline_stream::<Port>("Rule.rules", text.as_bytes())
                    .batch_bytes(batch)
                    .for_each_ordered(|_, _| seen += 1);
                assert_eq!(result.is_ok(), valid, "{batch} {tail:?} {result:?}");
                assert_eq!(seen, 30);
            }
        }
    }
}
