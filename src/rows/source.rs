//! Turn a document into windows of whole records.
use super::RowsError;
use super::block::Window;
use super::scan::Layout;
use crate::split::Walk;
use crate::{Input, Parser};
use rayon::in_place_scope;
use std::io::{ErrorKind, Read};
use toml::de::{DeTable, DeValue};

/// Reserve space for the incomplete record carried from the previous window.
const HEAD: usize = 64 * 1024;
/// Smallest task worth scheduling when a window is split among workers.
const MIN_BLOCK: usize = 16 * 1024;
const TASKS_PER_THREAD: usize = 24;

/// The text before the first record.
pub(super) enum Prefix<'a> {
    /// The records begin at this position.
    Rows(usize, DeTable<'a>),
    /// A small or unusual document, parsed as a whole.
    Whole(DeTable<'a>, Option<DeValue<'a>>),
}

/// The prefix has to be a complete document of its own. That also proves
/// that the first header is not part of a metadata string.
pub(super) fn prefix<'a>(
    layout: &Layout,
    input: Input<'a>,
    last: bool,
) -> Result<Prefix<'a>, RowsError> {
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
    let split = |table: DeTable<'a>| {
        let mut rows = None;
        let mut rest = DeTable::new();
        for (key, value) in table {
            if key.get_ref() == layout.name() {
                rows = Some(value.into_inner());
            } else {
                rest.insert(key, value);
            }
        }
        (rest, rows)
    };
    if let Walk::Boundary(at) = layout.follow(bytes, bom, bom) {
        let (table, rows) = split(parse(at)?);
        if rows.is_none() {
            return Ok(Prefix::Rows(at, table));
        }
    }
    // No callback has run yet, so an input that is completely in memory can
    // still use the full grammar for `item = [...]` and quoted headers.
    if last {
        let (table, rows) = split(parse(bytes.len())?);
        return Ok(Prefix::Whole(table, rows));
    }
    Err(RowsError::layout(
        0,
        "no [[name]] header with metadata before it fits in batch_bytes",
    ))
}

/// One batch for the scheduler.
pub(super) enum Work<'a> {
    Rows(Window<'a>),
    /// Records that the full grammar has already split.
    Parsed(Window<'a>, DeValue<'a>),
}

/// Records in memory. Rows can borrow from the input beyond the callback.
pub struct Slice<'a> {
    input: Input<'a>,
    /// Position of the first record after `metadata` has checked it.
    from: Option<usize>,
}

impl<'a> Slice<'a> {
    pub(super) fn new(input: Input<'a>) -> Self {
        Self { input, from: None }
    }

    pub(super) fn metadata(&mut self, layout: &Layout) -> Result<DeTable<'a>, RowsError> {
        Ok(match prefix(layout, self.input, true)? {
            Prefix::Rows(at, table) => {
                self.from = Some(at);
                table
            }
            Prefix::Whole(table, _) => table,
        })
    }

    pub(super) fn drive(
        self,
        parser: Parser,
        layout: &Layout,
        consume: impl FnOnce(Work<'a>, u64) -> Result<usize, RowsError>,
    ) -> Result<(), RowsError> {
        let mut window = Window {
            input: self.input,
            base: 0,
            from: 0,
            last: true,
            block: parser.block_bytes,
        };
        let from = match self.from {
            Some(at) => Ok(at),
            None => match prefix(layout, self.input, true)? {
                Prefix::Rows(at, _) => Ok(at),
                Prefix::Whole(_, rows) => Err(rows),
            },
        };
        let work = match from {
            Ok(at) => {
                window.from = at;
                Work::Rows(window)
            }
            Err(Some(rows)) => Work::Parsed(window, rows),
            Err(None) => return Ok(()),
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
        layout: &Layout,
        decode: impl FnOnce(DeTable<'_>) -> Result<M, RowsError>,
    ) -> Result<M, RowsError> {
        if self.first.is_none() {
            let mut buffer = Buffer::default();
            buffer.fill(&mut self.reader, self.batch)?;
            self.first = Some(buffer);
        }
        let buffer = self.first.get_or_insert_default();
        match prefix(layout, Input::Bytes(buffer.bytes()), buffer.last)? {
            Prefix::Rows(at, table) => {
                self.from = Some(at);
                decode(table)
            }
            Prefix::Whole(table, _) => decode(table),
        }
    }

    /// Two windows take turns: one is consumed while the reader fills the
    /// other. An incomplete record at the end moves to the next window.
    pub(super) fn drive(
        mut self,
        parser: Parser,
        layout: &Layout,
        mut consume: impl for<'w> FnMut(Work<'w>, u64) -> Result<usize, RowsError>,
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
            None => match prefix(layout, Input::Bytes(current.bytes()), current.last)? {
                Prefix::Rows(at, _) => at,
                Prefix::Whole(_, None) => return Ok(()),
                Prefix::Whole(_, Some(rows)) => {
                    let window = current.window(0, 0, parser.block_bytes);
                    return consume(Work::Parsed(window, rows), 0).map(drop);
                }
            },
        };
        let mut offset = 0;
        let mut next = Buffer::default();
        loop {
            let tasks = rayon::current_num_threads() * TASKS_PER_THREAD;
            let block = (current.bytes().len() / tasks)
                .max(MIN_BLOCK)
                .min(parser.block_bytes);
            let window = current.window(offset, from, block);
            if current.last {
                return consume(Work::Rows(window), offset).map(drop);
            }
            let mut read = Ok(());
            let end = in_place_scope(|scope| {
                scope.spawn(|_| read = next.fill(&mut self.reader, self.batch));
                consume(Work::Rows(window), offset)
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
