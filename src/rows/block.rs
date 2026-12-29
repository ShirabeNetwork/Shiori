//! Decode one block of records straight into a consumer.
use super::{BoxError, Pipeline, RowStats, RowsError, Shape, scan::Layout};
use crate::inline;
use crate::split::Walk;
use crate::{Input, TomlRow, decode::absolute, row::Cursor};
use serde::de::Error as _;
use std::ops::Range;
use toml::de::{DeTable, DeValue, Error, ValueDeserializer};

/// Contiguous input whose record boundaries are not known yet.
#[derive(Clone, Copy)]
pub(crate) struct Window<'a> {
    pub input: Input<'a>,
    /// Offset of the window in the whole document.
    pub base: u64,
    /// The first real record header.
    pub from: usize,
    /// The document ends with this window.
    pub last: bool,
    /// Target size of an independent task.
    pub block: usize,
}

/// A run of records beginning with a real header.
pub(super) struct Block {
    pub range: Range<usize>,
    /// How far a record that crosses `range.end` can be followed.
    pub limit: usize,
    /// The final record is complete at `limit`, even without a next header.
    pub closed: bool,
}

/// Shared by all workers of one operation.
pub(super) struct Decoder<'e, P> {
    pub shape: &'e Shape,
    pub pipeline: &'e P,
}

/// How far one operation came.
#[derive(Clone, Copy)]
pub(super) struct Progress {
    pub end: usize,
    /// `end` is after the bracket that closes an inline array.
    pub closed: bool,
}

impl<'a> Window<'a> {
    /// A complete document.
    pub fn whole(input: Input<'a>) -> Self {
        Self {
            input,
            base: 0,
            from: 0,
            last: true,
            block: 1,
        }
    }

    /// The text of a range, without a character that crosses its end or
    /// anything after the first invalid byte.
    pub fn valid(&self, range: Range<usize>) -> &'a str {
        let bytes = self.bytes();
        let mut end = range.end;
        while end > range.start && bytes.get(end).is_some_and(|b| b & 0xc0 == 0x80) {
            end -= 1;
        }
        self.input.text(range.start..end).unwrap_or_else(|| {
            let bytes = &bytes[range.start..end];
            let valid = std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len);
            std::str::from_utf8(&bytes[..valid]).unwrap_or_default()
        })
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.input.bytes()
    }

    pub fn error(&self, at: usize, error: Error) -> RowsError {
        let at = at + error.span().map_or(0, |span| span.start);
        RowsError::Toml {
            offset: self.base + at as u64,
            error,
        }
    }

    pub fn text(&self, range: Range<usize>) -> Result<&'a str, RowsError> {
        // The slow validator runs only to locate an error.
        self.input.text(range.clone()).ok_or_else(|| {
            let bytes = self.bytes().get(range.clone()).unwrap_or_default();
            let at = std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len);
            self.error(range.start + at, Error::custom("invalid UTF-8"))
        })
    }
}

impl<P> Decoder<'_, P> {
    /// Deliver every record that begins in the block, in source order, and
    /// return the position of the first header not consumed. The records
    /// before an error have been delivered, none after it.
    ///
    /// The generated decoder consumes complete values, including multiline
    /// arrays, before it accepts the next header. Only explicit Serde rows
    /// use `follow` to isolate a record for the general parser.
    pub fn decode<'a>(
        &self,
        window: &Window<'a>,
        block: Block,
        stats: &mut RowStats,
        mut sink: impl FnMut(P::Item) -> Result<(), BoxError>,
    ) -> Result<Progress, RowsError>
    where
        P: Pipeline<'a>,
    {
        match self.shape {
            Shape::Tables(layout) => {
                let end = self.tables(layout, window, block, stats, sink)?;
                Ok(Progress { end, closed: false })
            }
            Shape::Inline(_) => {
                // The end of the document is not a boundary. Going past it
                // reports a missing bracket.
                let mut range = block.range;
                range.end += usize::from(window.last && range.end == window.bytes().len());
                let read = <P::Row as TomlRow<'a>>::read_inline;
                let deliver = |row| {
                    stats.rows += 1;
                    match self.pipeline.apply(row) {
                        Some(item) => sink(item).map_err(RowsError::Consumer),
                        None => Ok(()),
                    }
                };
                let walk = inline::rows(window, range, block.limit, block.closed, read, deliver)?;
                Ok(match walk {
                    inline::Walk::Boundary(end) | inline::Walk::End(end) => {
                        Progress { end, closed: false }
                    }
                    inline::Walk::Closed(at) => Progress {
                        end: at + 1,
                        closed: true,
                    },
                })
            }
        }
    }

    fn tables<'a>(
        &self,
        layout: &Layout,
        window: &Window<'a>,
        block: Block,
        stats: &mut RowStats,
        mut sink: impl FnMut(P::Item) -> Result<(), BoxError>,
    ) -> Result<usize, RowsError>
    where
        P: Pipeline<'a>,
    {
        let Range { start, end } = block.range;
        let header = layout.header();
        let bytes = window.bytes();
        let text = window
            .input
            .text(start..end)
            .unwrap_or_else(|| valid_rows(layout, &bytes[start..end]));
        let mut at = start;
        let mut deliver = |row| match self.pipeline.apply(row) {
            Some(item) => sink(item).map_err(RowsError::Consumer),
            None => Ok(()),
        };
        if <P::Row as TomlRow<'a>>::DIRECT {
            let mut cursor = Cursor::new(text);
            while !cursor.done() {
                let row_start = start + text.len() - cursor.remaining();
                if cursor.row_header(header).is_none() {
                    return Err(RowsError::layout(
                        window.base + row_start as u64,
                        "another table follows the rows",
                    ));
                }
                let row = cursor
                    .line_end()
                    .and_then(|_| P::Row::read(&mut cursor))
                    .filter(|_| cursor.end_of_row() == Some(true));
                let Some(row) = row else {
                    // In a sequential stream the last candidate can be inside
                    // a multiline string. Carry the open row to the next read.
                    if !block.closed
                        && matches!(
                            layout.follow(&bytes[..block.limit], row_start, row_start + 1),
                            Walk::End(_)
                        )
                    {
                        return Ok(row_start);
                    }
                    return Err(window.error(
                        start + text.len() - cursor.remaining(),
                        Error::custom("invalid or unsupported field in a direct row"),
                    ));
                };
                stats.rows += 1;
                deliver(row)?;
            }
            if text.len() < end - start {
                // Report the byte of the invalid code unit.
                window.text(start..end)?;
            }
            return Ok(end);
        }
        // Only a row explicitly marked parallel(serde) gets this decoder.
        while at < end {
            let stop = match layout.follow(&bytes[..block.limit], at, at + 1) {
                Walk::Boundary(next) => next,
                Walk::End(_) if block.closed => block.limit,
                Walk::End(_) => return Ok(at),
            };
            general(layout, window, at..stop, |row| {
                stats.rows += 1;
                stats.general_rows += 1;
                deliver(row)
            })?;
            at = stop;
        }
        Ok(at)
    }
}

// With invalid UTF-8 in the block, keep the direct path for the records
// before it. The record that contains it fails before delivery.
fn valid_rows<'a>(layout: &Layout, bytes: &'a [u8]) -> &'a str {
    let valid = std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len);
    let end = layout.last_candidate(&bytes[..valid], 0).unwrap_or(0);
    std::str::from_utf8(&bytes[..end]).unwrap_or_default()
}

// Uncommon spellings such as `[[ name ]]` can put several records into
// one fragment. Each is still delivered before the next is converted.
fn general<'a, R: TomlRow<'a>>(
    layout: &Layout,
    window: &Window<'a>,
    range: Range<usize>,
    deliver: impl FnMut(R) -> Result<(), RowsError>,
) -> Result<(), RowsError> {
    let start = range.start;
    let table = DeTable::parse(window.text(range)?).map_err(|e| window.error(start, e))?;
    let mut rows = None;
    for (key, value) in table.into_inner() {
        if key.get_ref() != layout.name() {
            return Err(RowsError::layout(
                window.base + (start + key.span().start) as u64,
                "another table follows the rows",
            ));
        }
        rows = Some(value.into_inner());
    }
    each_row(window, rows, start, deliver)
}

/// Convert already parsed records one by one. `at` is the position of the
/// parsed text in the window.
fn each_row<'a, R: TomlRow<'a>>(
    window: &Window<'a>,
    rows: Option<DeValue<'a>>,
    at: usize,
    mut deliver: impl FnMut(R) -> Result<(), RowsError>,
) -> Result<(), RowsError> {
    let rows = match rows {
        None => return Ok(()),
        Some(DeValue::Array(rows)) => rows,
        Some(_) => {
            return Err(RowsError::layout(
                window.base + at as u64,
                "the row table is not an array",
            ));
        }
    };
    let origin = window.base + at as u64;
    let rebase = (origin != 0)
        .then(|| usize::try_from(origin).ok())
        .flatten();
    for row in rows {
        let head = row.span().start as u64;
        let row = match rebase {
            Some(base) => absolute(row, base),
            None => row,
        };
        let row = R::deserialize(ValueDeserializer::from(row)).map_err(|error| {
            let offset = match (error.span(), rebase) {
                (Some(span), Some(_)) => span.start as u64,
                (Some(span), None) => origin + span.start as u64,
                (None, _) => origin + head,
            };
            RowsError::Toml { offset, error }
        })?;
        deliver(row)?;
    }
    Ok(())
}
