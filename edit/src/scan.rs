//! Lexical navigation of a large TOML text. This is intentionally separate
//! from schema validation and never materializes a value or a symbol table.
use crate::{Change, Editor, ReadAt, Replacement};
use memchr::memchr;
use std::{
    io::{self, Write},
    ops::{ControlFlow, Range},
};

/// Literal TOML spellings. The root header is "", other headers include
/// their brackets. A dotted or quoted key is returned as written.
#[derive(Debug)]
pub struct Assignment<'a> {
    /// One-based line of the key, even if its value spans several lines.
    pub line: u64,
    pub header: &'a str,
    pub key: &'a str,
    pub value: Range<u64>,
}

pub(crate) enum Event<'a> {
    Header { raw: &'a str, line_start: u64 },
    Assignment(Assignment<'a>),
}

/// Encode one TOML basic string, including the surrounding double quotes.
pub fn quote(text: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x00'..='\x1f' | '\x7f' => write!(out, "\\u{:04X}", c as u32).unwrap(),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

impl<S: ReadAt> Editor<S> {
    /// Walk assignments without reading an entire line, array or string.
    /// Return Break to stop at a selected assignment.
    pub fn scan(&self, mut visit: impl FnMut(Assignment<'_>) -> ControlFlow<()>) -> io::Result<()> {
        self.unchanged()?;
        Scanner::new(self).walk(|a| Ok(visit(a)))
    }

    pub(crate) fn range_events(
        &self,
        range: Range<u64>,
        visit: impl FnMut(Event<'_>) -> io::Result<ControlFlow<()>>,
    ) -> io::Result<()> {
        Scanner::range(self, range).events(visit)
    }

    // Visit only the immediate fields of a selected inline table. Insert at
    // the end of the last value, before any trailing comma/comment.
    pub(crate) fn inline_fields(
        &self,
        range: Range<u64>,
        mut visit: impl FnMut(&str, Range<u64>) -> io::Result<()>,
    ) -> io::Result<(u64, bool)> {
        let mut s = Scanner::range(self, range);
        if !s.take(b'{')? {
            return Err(s.error("expected an inline table, found a scalar or array"));
        }
        let mut insert = s.offset();
        let mut populated = false;
        let mut key = Vec::new();
        loop {
            s.trivia()?;
            if s.take(b'}')? {
                break;
            }
            s.name(false, &mut key)?;
            if !s.take(b'=')? {
                return Err(s.error("expected equals in inline table"));
            }
            let value = s.value(true)?;
            insert = value.end;
            populated = true;
            visit(
                std::str::from_utf8(&key).map_err(|_| s.error("invalid key UTF-8"))?,
                value,
            )?;
            s.trivia()?;
            if s.take(b'}')? {
                break;
            }
            if !s.take(b',')? {
                return Err(s.error("expected comma in inline table"));
            }
        }
        if s.peek()?.is_some() {
            return Err(s.error("trailing data after inline table"));
        }
        Ok((insert, populated))
    }

    /// The occurrence number is zero-based among matching assignments.
    pub fn find(
        &self,
        header: &str,
        key: &str,
        mut occurrence: usize,
    ) -> io::Result<Option<Range<u64>>> {
        let mut found = None;
        self.scan(|a| {
            if a.header == header && a.key == key {
                if occurrence == 0 {
                    found = Some(a.value);
                    return ControlFlow::Break(());
                }
                occurrence -= 1;
            }
            ControlFlow::Continue(())
        })?;
        Ok(found)
    }

    /// Scan and emit in order, even if every assignment changes. This
    /// keeps only the current replacement and fixed-size buffers. The
    /// independent sink can contain a prefix on error. Use a staged file
    /// if publication must be atomic. Any pending plan must be cleared first.
    pub fn rewrite_to(
        &self,
        output: impl Write,
        mut choose: impl FnMut(Assignment<'_>) -> Option<String>,
    ) -> io::Result<u64> {
        if !self.changes.is_empty() {
            return Err(crate::invalid("pending edits would be ignored"));
        }
        self.unchanged()?;
        let mut output = io::BufWriter::with_capacity(WINDOW, output);
        let mut copy = CopyWindow::new(self);
        let mut pos = 0;
        let mut count = 0;
        Scanner::new(self).walk(|a| {
            let value = a.value.clone();
            if let Some(text) = choose(a) {
                copy.emit(pos..value.start, &mut output)?;
                output.write_all(text.as_bytes())?;
                pos = value.end;
                count += 1;
            }
            Ok(ControlFlow::Continue(()))
        })?;
        copy.emit(pos..self.source_len(), &mut output)?;
        self.unchanged()?;
        output.flush()?;
        Ok(count)
    }

    /// Collect only requested replacements. A scan error adds no changes.
    pub fn rewrite(
        &mut self,
        mut choose: impl FnMut(Assignment<'_>) -> Option<String>,
    ) -> io::Result<usize> {
        let mut staged = Vec::new();
        self.scan(|a| {
            let original = a.value.clone();
            if let Some(text) = choose(a) {
                staged.push(Change {
                    original,
                    replacement: Replacement::Text(text),
                });
            }
            ControlFlow::Continue(())
        })?;
        let n = staged.len();
        self.changes.extend(staged);
        Ok(n)
    }
}

pub(crate) const WINDOW: usize = 128 * 1024;
pub(crate) const MAX_NAME: u64 = 64 * 1024;
// A second independent forward cursor retains the bytes between edits.
// Adjacent tiny changes share a read. Large discarded values are skipped.
struct CopyWindow<'a, S> {
    source: &'a Editor<S>,
    start: u64,
    buf: Vec<u8>,
}

impl<'a, S: ReadAt> CopyWindow<'a, S> {
    fn new(source: &'a Editor<S>) -> Self {
        Self {
            source,
            start: 0,
            buf: Vec::with_capacity(WINDOW),
        }
    }
    fn emit(&mut self, range: Range<u64>, out: &mut impl Write) -> io::Result<()> {
        let mut pos = range.start;
        while pos < range.end {
            if pos >= self.start + self.buf.len() as u64 {
                self.start = pos;
                let size = (self.source.source_len() - pos).min(WINDOW as u64) as usize;
                self.buf.resize(size, 0);
                self.source.read_at(pos, &mut self.buf)?;
            }
            let start = (pos - self.start) as usize;
            let end = (range.end - self.start).min(self.buf.len() as u64) as usize;
            out.write_all(&self.buf[start..end])?;
            pos += (end - start) as u64;
        }
        Ok(())
    }
}

struct Scanner<'a, S> {
    source: &'a Editor<S>,
    start: u64,
    end: u64,
    buf: Vec<u8>,
    pos: usize,
    line: u64,
    stack: Vec<u8>,
}
impl<'a, S: ReadAt> Scanner<'a, S> {
    fn new(source: &'a Editor<S>) -> Self {
        Self::range(source, 0..source.source_len())
    }
    fn range(source: &'a Editor<S>, range: Range<u64>) -> Self {
        Self {
            source,
            start: range.start,
            end: range.end,
            buf: Vec::with_capacity((range.end - range.start).min(WINDOW as u64) as usize),
            pos: 0,
            line: 1,
            stack: Vec::new(),
        }
    }
    fn error(&self, msg: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{msg} at byte {}", self.offset()),
        )
    }
    #[inline]
    fn offset(&self) -> u64 {
        self.start + self.pos as u64
    }
    #[cold]
    fn refill(&mut self) -> io::Result<()> {
        self.start = self.offset();
        self.pos = 0;
        let size = (self.end - self.start).min(WINDOW as u64) as usize;
        self.buf.resize(size, 0);
        if size != 0 {
            self.source.read_at(self.start, &mut self.buf)?;
        }
        Ok(())
    }
    #[inline]
    fn peek(&mut self) -> io::Result<Option<u8>> {
        if self.pos == self.buf.len() {
            self.refill()?;
        }
        Ok(self.buf.get(self.pos).copied())
    }
    #[inline]
    fn take(&mut self, b: u8) -> io::Result<bool> {
        if self.peek()? == Some(b) {
            self.pos += 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn comment(&mut self) -> io::Result<()> {
        while self.peek()?.is_some() {
            if let Some(i) = memchr(b'\n', &self.buf[self.pos..]) {
                self.pos += i + 1;
                self.line += 1;
                break;
            }
            self.pos = self.buf.len();
        }
        Ok(())
    }
    fn space(&mut self) -> io::Result<()> {
        while matches!(self.peek()?, Some(b' ' | b'\t')) {
            self.pos += 1;
        }
        Ok(())
    }
    fn trivia(&mut self) -> io::Result<()> {
        loop {
            self.space()?;
            match self.peek()? {
                Some(b'#') => self.comment()?,
                Some(b'\n' | b'\r') => self.newline()?,
                _ => return Ok(()),
            }
        }
    }

    fn newline(&mut self) -> io::Result<()> {
        self.take(b'\r')?;
        if !self.take(b'\n')? {
            return Err(self.error("expected LF after CR"));
        }
        self.line += 1;
        Ok(())
    }

    // Consume a quote, including the optional fourth and fifth end quotes
    // of a multiline string. Escaped quotes cannot close a basic string.
    fn quoted(&mut self, q: u8, allow_multi: bool) -> io::Result<()> {
        self.pos += 1;
        let multi = self.take(q)?;
        if multi && !self.take(q)? {
            return Ok(());
        }
        if multi && !allow_multi {
            return Err(self.error("multiline key"));
        }
        loop {
            let b = self.peek()?.ok_or_else(|| self.error("unclosed string"))?;
            self.pos += 1;
            if b == q {
                if !multi {
                    return Ok(());
                }
                if self.take(q)? && self.take(q)? {
                    if self.take(q)? {
                        self.take(q)?;
                    }
                    return Ok(());
                }
            } else if b == b'\\' && q == b'"' {
                let next = self
                    .peek()?
                    .ok_or_else(|| self.error("incomplete escape"))?;
                if !multi && matches!(next, b'\n' | b'\r') {
                    return Err(self.error("newline in string"));
                }
                self.line += u64::from(next == b'\n');
                self.pos += 1;
            } else if matches!(b, b'\r' | b'\n') {
                if !multi {
                    return Err(self.error("newline in string"));
                }
                self.line += u64::from(b == b'\n');
            }
        }
    }

    fn name(&mut self, header: bool, out: &mut Vec<u8>) -> io::Result<()> {
        let start = self.offset();
        while let Some(b) = self.peek()? {
            match b {
                b'"' | b'\'' => self.quoted(b, false)?,
                b'#' | b'\r' | b'\n' | b'=' => break,
                _ => self.pos += 1,
            }
            if self.offset() - start > MAX_NAME {
                return Err(self.error("header or key exceeds 64 KiB"));
            }
        }
        let len = (self.offset() - start) as usize;
        out.resize(len, 0);
        if start >= self.start {
            out.copy_from_slice(&self.buf[(start - self.start) as usize..self.pos]);
        } else {
            self.source.read_at(start, out)?;
        }
        while matches!(out.last(), Some(b' ' | b'\t')) {
            out.pop();
        }
        if out.is_empty() || (header && (out.last() != Some(&b']') || self.peek()? == Some(b'='))) {
            return Err(self.error("invalid header or key"));
        }
        Ok(())
    }

    fn value(&mut self, inline: bool) -> io::Result<Range<u64>> {
        self.space()?;
        let start = self.offset();
        let mut end = start;
        while let Some(b) = self.peek()? {
            match b {
                b',' | b'}' if inline && self.stack.is_empty() => break,
                b'#' | b'\n' | b'\r' if self.stack.is_empty() => break,
                b'#' => {
                    self.comment()?;
                    continue;
                }
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.line += u64::from(b == b'\n');
                    self.pos += 1;
                    continue;
                }
                b'"' | b'\'' => self.quoted(b, true)?,
                b'[' | b'{' => {
                    if self.stack.len() >= 1024 {
                        return Err(self.error("nesting limit"));
                    }
                    self.stack.push(if b == b'[' { b']' } else { b'}' });
                    self.pos += 1;
                }
                b']' | b'}' => {
                    if self.stack.pop() != Some(b) {
                        return Err(self.error("unmatched delimiter"));
                    }
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
            end = self.offset();
        }
        if !self.stack.is_empty() || start == end {
            return Err(self.error("incomplete value"));
        }
        Ok(start..end)
    }

    fn walk(
        self,
        mut visit: impl FnMut(Assignment<'_>) -> io::Result<ControlFlow<()>>,
    ) -> io::Result<()> {
        self.events(|event| match event {
            Event::Header { .. } => Ok(ControlFlow::Continue(())),
            Event::Assignment(a) => visit(a),
        })
    }

    fn events(
        mut self,
        mut visit: impl FnMut(Event<'_>) -> io::Result<ControlFlow<()>>,
    ) -> io::Result<()> {
        self.refill()?;
        if self.start == 0 && self.buf.starts_with(b"\xef\xbb\xbf") {
            self.pos += 3;
        }
        let (mut header, mut key) = (Vec::new(), Vec::new());
        loop {
            let line_start = self.offset();
            self.space()?;
            match self.peek()? {
                None => break,
                Some(b'#') => self.comment()?,
                Some(b'\n' | b'\r') => self.newline()?,
                Some(b'[') => {
                    self.name(true, &mut header)?;
                    let raw = std::str::from_utf8(&header)
                        .map_err(|_| self.error("invalid header UTF-8"))?;
                    if visit(Event::Header { raw, line_start })?.is_break() {
                        break;
                    }
                }
                Some(_) => {
                    self.name(false, &mut key)?;
                    if !self.take(b'=')? {
                        return Err(self.error("missing equals"));
                    }
                    let line = self.line;
                    let value = self.value(false)?;
                    let assignment = Assignment {
                        line,
                        header: std::str::from_utf8(&header)
                            .map_err(|_| self.error("invalid header UTF-8"))?,
                        key: std::str::from_utf8(&key)
                            .map_err(|_| self.error("invalid key UTF-8"))?,
                        value,
                    };
                    if visit(Event::Assignment(assignment))?.is_break() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
