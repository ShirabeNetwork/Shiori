//! Decode one block of records straight into a consumer.
use super::{BoxError, Pipeline, RowStats, RowsError, scan::Layout};
use crate::split::Walk;
use crate::{Input, TomlRow, decode::absolute, row::Cursor};
use serde::de::Error as _;
use std::ops::Range;
use toml::de::{DeTable, DeValue, Error, ValueDeserializer};

/// Contiguous input whose record boundaries are not known yet.
#[derive(Clone, Copy)]
pub(super) struct Window<'a> {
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
    pub layout: &'e Layout,
    pub pipeline: &'e P,
}

impl<'a> Window<'a> {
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
    /// arrays, before it accepts the next header. For other syntax, `follow`
    /// finds the end of the record before the general parser reads it.
    pub fn decode<'a>(
        &self,
        window: &Window<'a>,
        block: Block,
        stats: &mut RowStats,
        mut sink: impl FnMut(P::Item) -> Result<(), BoxError>,
    ) -> Result<usize, RowsError>
    where
        P: Pipeline<'a>,
    {
        let Range { start, end } = block.range;
        let header = self.layout.header();
        let bytes = window.bytes();
        let text = window
            .input
            .text(start..end)
            .unwrap_or_else(|| self.valid_rows(&bytes[start..end]));
        let mut at = start;
        let mut deliver = |row| match self.pipeline.apply(row) {
            Some(item) => sink(item).map_err(RowsError::Consumer),
            None => Ok(()),
        };
        loop {
            let rest = text.get(at - start..).unwrap_or_default();
            let mut cursor = Cursor::new(rest);
            if <P::Row as TomlRow<'a>>::DIRECT && cursor.eat(header).is_some() {
                let first = at;
                while let Some((row, next)) = direct::<P::Row>(cursor, header) {
                    let left = next.map_or(0, |c| c.remaining() + header.len());
                    at = first + rest.len() - left;
                    stats.rows += 1;
                    deliver(row)?;
                    let Some(next) = next else { break };
                    cursor = next;
                }
            }
            if at >= end {
                return Ok(at);
            }
            let stop = match self.layout.follow(&bytes[..block.limit], at, at + 1) {
                Walk::Boundary(next) => next,
                Walk::End(_) if block.closed => block.limit,
                Walk::End(_) => return Ok(at),
            };
            self.general(window, at..stop, |row| {
                stats.rows += 1;
                stats.general_rows += 1;
                deliver(row)
            })?;
            at = stop;
        }
    }

    // With invalid UTF-8 in the block, keep the direct path for the records
    // before it. The record that contains it fails in the general path.
    fn valid_rows<'a>(&self, bytes: &'a [u8]) -> &'a str {
        let valid = std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len);
        let end = self.layout.last_candidate(&bytes[..valid], 0).unwrap_or(0);
        std::str::from_utf8(&bytes[..end]).unwrap_or_default()
    }

    // Uncommon spellings such as `[[ name ]]` can put several records into
    // one fragment. Each is still delivered before the next is converted.
    fn general<'a, R: TomlRow<'a>>(
        &self,
        window: &Window<'a>,
        range: Range<usize>,
        deliver: impl FnMut(R) -> Result<(), RowsError>,
    ) -> Result<(), RowsError> {
        let start = range.start;
        let table = DeTable::parse(window.text(range)?).map_err(|e| window.error(start, e))?;
        let mut rows = None;
        for (key, value) in table.into_inner() {
            if key.get_ref() != self.layout.name() {
                return Err(RowsError::layout(
                    window.base + (start + key.span().start) as u64,
                    "another table follows the rows",
                ));
            }
            rows = Some(value.into_inner());
        }
        each_row(window, rows, start, deliver)
    }
}

/// Convert already parsed records one by one. `at` is the position of the
/// parsed text in the window.
pub(super) fn each_row<'a, R: TomlRow<'a>>(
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
    // Generated decoders have no field type that can observe a span.
    let rebase = (!R::DIRECT && origin != 0)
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

/// Read the fields after a header. A record counts only if another header or
/// the end of the block follows it. Returns the position after that header.
#[inline]
fn direct<'a, R: TomlRow<'a>>(mut c: Cursor<'a>, header: &str) -> Option<(R, Option<Cursor<'a>>)> {
    c.line_end()?;
    let row = R::read(&mut c)?;
    c.end_of_row()?;
    if c.done() {
        return Some((row, None));
    }
    c.eat(header)?;
    Some((row, Some(c)))
}
