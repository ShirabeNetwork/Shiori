//! Turn a document into windows of whole records.
use super::block::{Progress, Window};
use super::scan::Layout;
use super::{RowsError, Shape};
use crate::inline::{self, Target};
use crate::split::Walk;
use crate::{Input, Parser};
use rayon::in_place_scope;
use std::io::{ErrorKind, Read};
use toml::de::DeTable;

/// Reserve space for the incomplete record carried from the previous window.
const HEAD: usize = 64 * 1024;
/// Smallest task worth scheduling when a window is split among workers.
const MIN_BLOCK: usize = 16 * 1024;
const TASKS_PER_THREAD: usize = 24;

/// The prefix has to be a complete document of its own. That also proves
/// that the first header is not part of a metadata string.
pub(super) fn prefix<'a>(
    layout: &Layout,
    input: Input<'a>,
    last: bool,
) -> Result<(usize, DeTable<'a>), RowsError> {
    let bytes = input.bytes();
    let window = Window {
        input,
        base: 0,
        from: 0,
        last,
        block: 1,
    };
    let bom = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let parse = |end| {
        DeTable::parse(window.text(0..end)?)
            .map(|table| table.into_inner())
            .map_err(|error| window.error(0, error))
    };
    if let Walk::Boundary(at) = layout.follow(bytes, bom, bom) {
        let table = parse(at)?;
        if table.contains_key(layout.name()) {
            return Err(RowsError::layout(
                0,
                "metadata already defines the row array",
            ));
        }
        return Ok((at, table));
    }
    if last && crate::value::only_trivia(window.text(bom..bytes.len())?) {
        return Ok((bytes.len(), DeTable::new()));
    }
    Err(RowsError::layout(
        0,
        "expected a canonical [[name]] header in the first window",
    ))
}

fn first_window<'a>(
    shape: &Shape,
    input: Input<'a>,
    last: bool,
) -> Result<(usize, DeTable<'a>), RowsError> {
    match shape {
        Shape::Tables(layout) => prefix(layout, input, last),
        Shape::Inline(target) => {
            let bytes = input.bytes();
            let from = target.locate(bytes).ok_or_else(|| {
                let message = if last {
                    inline::NOT_FOUND
                } else {
                    "no `key = [` with metadata before it fits in batch_bytes"
                };
                RowsError::layout(0, message)
            })?;
            let table = open_array(target, input, from, bytes.len())?;
            Ok((from, table))
        }
    }
}

/// The first row of an inline array and the text around it. `end` is after
/// the array, or the end of a window that does not show what follows it.
fn open_array<'a>(
    target: &Target,
    input: Input<'a>,
    from: usize,
    end: usize,
) -> Result<DeTable<'a>, RowsError> {
    let mut table = target.metadata(input, from - 1..end)?;
    target.take(&mut table);
    Ok(table)
}

/// A batch with the block boundaries if they are already known.
pub(super) struct Work<'a>(pub Window<'a>, pub Option<inline::Cuts>);

/// Records in memory. Rows can borrow from the input beyond the callback.
pub struct Slice<'a> {
    input: Input<'a>,
    /// Set after `metadata` has checked the text around the rows.
    ready: Option<Work<'a>>,
}

impl<'a> Slice<'a> {
    pub(super) fn new(input: Input<'a>) -> Self {
        Self { input, ready: None }
    }

    /// Everything that has to be certain before the first callback.
    fn prepare(&self, parser: Parser, shape: &Shape) -> Result<(DeTable<'a>, Work<'a>), RowsError> {
        let mut window = Window {
            block: parser.block_bytes,
            ..Window::whole(self.input)
        };
        match shape {
            Shape::Tables(layout) => {
                let (at, table) = prefix(layout, self.input, true)?;
                window.from = at;
                Ok((table, Work(window, None)))
            }
            Shape::Inline(target) => {
                let bytes = self.input.bytes();
                let from = target
                    .locate(bytes)
                    .ok_or_else(|| RowsError::layout(0, inline::NOT_FOUND))?;
                // The blocks also show where the array ends, and with it
                // the rest of the document.
                let cuts = inline::cuts(bytes, from, true, parser.block_bytes);
                let table = open_array(target, self.input, from, cuts.end)?;
                window.from = from;
                window.input = self.input.until(cuts.end);
                Ok((table, Work(window, Some(cuts))))
            }
        }
    }

    pub(super) fn metadata(
        &mut self,
        parser: Parser,
        shape: &Shape,
    ) -> Result<DeTable<'a>, RowsError> {
        let (table, work) = self.prepare(parser, shape)?;
        self.ready = Some(work);
        Ok(table)
    }

    pub(super) fn drive(
        mut self,
        parser: Parser,
        shape: &Shape,
        consume: impl FnOnce(Work<'a>, u64) -> Result<Progress, RowsError>,
    ) -> Result<(), RowsError> {
        let work = match self.ready.take() {
            Some(work) => work,
            None => self.prepare(parser, shape)?.1,
        };
        consume(work, 0).map(drop)
    }
}

/// Records from a reader. Rows borrow from a window that is reused, so they
/// live only for the duration of a callback.
pub struct Stream<'r> {
    /// One virtual call per read. Rows never go through it.
    reader: Box<dyn Read + Send + 'r>,
    pub(super) batch: usize,
    first: Option<Buffer>,
    from: Option<usize>,
}

impl<'r> Stream<'r> {
    pub(super) fn new(reader: impl Read + Send + 'r) -> Self {
        Self {
            reader: Box::new(reader),
            batch: 8 * 1024 * 1024,
            first: None,
            from: None,
        }
    }

    pub(super) fn metadata<M>(
        &mut self,
        shape: &Shape,
        decode: impl FnOnce(DeTable<'_>) -> Result<M, RowsError>,
    ) -> Result<M, RowsError> {
        if self.first.is_none() {
            let mut buffer = Buffer::default();
            buffer.fill(&mut self.reader, self.batch)?;
            self.first = Some(buffer);
        }
        let buffer = self.first.get_or_insert_default();
        let (at, table) = first_window(shape, Input::Bytes(buffer.bytes()), buffer.last)?;
        self.from = Some(at);
        decode(table)
    }

    /// Two windows take turns: one is consumed while the reader fills the
    /// other. An incomplete record at the end moves to the next window.
    pub(super) fn drive(
        mut self,
        parser: Parser,
        shape: &Shape,
        mut consume: impl for<'w> FnMut(Work<'w>, u64) -> Result<Progress, RowsError>,
    ) -> Result<(), RowsError> {
        let mut current = match self.first.take() {
            Some(buffer) => buffer,
            None => {
                let mut buffer = Buffer::default();
                buffer.fill(&mut self.reader, self.batch)?;
                buffer
            }
        };
        let mut from = match self.from {
            Some(at) => at,
            None => first_window(shape, Input::Bytes(current.bytes()), current.last)?.0,
        };
        let mut offset = 0;
        let mut next = Buffer::default();
        // After an inline array only the remaining text has to be checked.
        let mut closed = false;
        loop {
            let tasks = rayon::current_num_threads() * TASKS_PER_THREAD;
            let block = (current.bytes().len() / tasks)
                .max(MIN_BLOCK)
                .min(parser.block_bytes);
            let window = current.window(offset, from, block);
            let mut step = || {
                if !closed {
                    let progress = consume(Work(window, None), offset)?;
                    closed = progress.closed;
                    if !closed {
                        return Ok(progress.end);
                    }
                    return inline::trailing(&window, progress.end);
                }
                inline::trailing(&window, from)
            };
            if current.last {
                return step().map(drop);
            }
            let mut read = Ok(());
            let end = in_place_scope(|scope| {
                scope.spawn(|_| read = next.fill(&mut self.reader, self.batch));
                step()
            })?;
            let rest = &current.bytes()[end..];
            offset += end as u64;
            read?;
            if rest.len() > self.batch {
                return Err(RowsError::layout(
                    offset,
                    "a row and the text after it exceed batch_bytes",
                ));
            }
            next.prepend(rest);
            from = 0;
            std::mem::swap(&mut current, &mut next);
        }
    }
}

#[derive(Default)]
struct Buffer {
    data: Vec<u8>,
    start: usize,
    end: usize,
    /// The reader has nothing after this buffer.
    last: bool,
}

impl Buffer {
    fn bytes(&self) -> &[u8] {
        &self.data[self.start..self.end]
    }

    fn window(&self, base: u64, from: usize, block: usize) -> Window<'_> {
        Window {
            input: Input::Bytes(self.bytes()),
            base,
            from,
            last: self.last,
            block,
        }
    }

    /// Read up to `batch` bytes behind the reserved space. Storage is
    /// initialized once and then reused.
    fn fill(&mut self, reader: &mut impl Read, batch: usize) -> std::io::Result<()> {
        const GROW: usize = 8 * 1024 * 1024;
        let full = HEAD.saturating_add(batch);
        (self.start, self.end, self.last) = (HEAD, HEAD, false);
        while self.end < full {
            if self.end >= self.data.len() {
                let len = full.min((self.data.len() * 2).max(HEAD + GROW));
                if self.data.is_empty() {
                    self.data = vec![0; len];
                } else {
                    self.data.resize(len, 0);
                }
            }
            let space = full.min(self.data.len());
            match reader.read(&mut self.data[self.end..space]) {
                Ok(0) => {
                    self.last = true;
                    break;
                }
                Ok(n) => self.end += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn prepend(&mut self, rest: &[u8]) {
        if rest.len() > self.start {
            let mut data = Vec::with_capacity(HEAD + rest.len() + self.data.len());
            data.resize(HEAD, 0);
            data.extend_from_slice(rest);
            data.extend_from_slice(self.bytes());
            (self.start, self.end) = (HEAD, data.len());
            self.data = data;
            return;
        }
        let end = self.start;
        self.start -= rest.len();
        self.data[self.start..end].copy_from_slice(rest);
    }
}
