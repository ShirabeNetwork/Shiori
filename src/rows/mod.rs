//! Consume a large array of tables row by row, in parallel or in order.
//!
//! A pipeline states what each step depends on. The scheduler uses that to
//! decide which work runs where:
//!
//! | Step | Runs | Order |
//! | --- | --- | --- |
//! | decode, [`filter`](Rows::filter), [`map`](Rows::map) | On all workers | Independent |
//! | [`for_each_ordered`](Rows::for_each_ordered) | On the calling thread, while workers decode ahead | Source order |
//! | [`par_for_each`](Rows::par_for_each) | In the decoding loop of each worker | None |
//! | [`fold`](Rows::fold) + [`reduce`](Fold::reduce) | Folds in the decoding loop, merges per task | Partial results merge in source order |
//!
//! ```
//! use shiori_parse::{Parser, TomlRow};
//! use serde::Deserialize;
//!
//! #[derive(Deserialize, TomlRow)]
//! struct Item<'a> {
//!     name: &'a str,
//!     price: f64,
//! }
//!
//! fn main() -> Result<(), shiori_parse::RowsError> {
//!     let text = "[[item]]\nname = 'tea'\nprice = 4.5\n[[item]]\nname = 'jam'\nprice = 3.0\n";
//!     let parser = Parser::default();
//!
//!     // A stream can read from any `Read + Send` input. Only bounded windows stay in memory.
//!     let mut lines = Vec::new();
//!     parser
//!         .stream::<Item>("item", text.as_bytes())
//!         .filter(|item| item.price > 4.0)
//!         .map(|item| format!("{}: {:.2}", item.name, item.price))
//!         .for_each_ordered(|_, line| lines.push(line))?;
//!     assert_eq!(lines, ["tea: 4.50"]);
//!
//!     let total = parser
//!         .rows::<Item>("item", text)
//!         .fold(|| 0.0, |sum, _, item| *sum += item.price)
//!         .reduce(|a, b| a + b)?;
//!     assert_eq!(total, 7.5);
//!     Ok(())
//! }
//! ```
//!
//! # Input
//!
//! The document is optional metadata followed by `[[name]]` records up to
//! the end, with the header at the start of a line. Other tables after the
//! first record are an error. Except for empty or comment-only input, the
//! first window must contain a header. Use [`Parser::inline_rows`] for
//! an array of inline tables. Direct readers never retry a row with Serde.
//!
//! # What a callback can rely on
//!
//! - Each row is delivered at most once, and only after its boundaries are
//!   certain. Text inside a multiline string never becomes a row, and no
//!   path starts over after a callback has run.
//! - Ordered consumers stop at the first error. No later callback runs.
//! - Unordered consumers can also see rows from other blocks of the batch
//!   that contains the error. Earlier effects are not rolled back.
//! - A panic in a callback reaches the caller after the workers have stopped.
pub(crate) mod block;
mod run;
pub(crate) mod scan;
mod source;

use crate::inline::Target;
use crate::{Input, Parser, RowFamily, TomlRow};
use block::Decoder;
use scan::Layout;
use serde::{Deserialize, de::DeserializeOwned};
use source::Work;
pub use source::{Slice, Stream};
use std::{fmt, io, marker::PhantomData};
use toml::de::{DeTable, Error};

/// Any error returned by a callback. `?` converts into it.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Position of the batch that a row came from.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct RowContext {
    /// Byte offset of the batch in the document. The first batch starts at
    /// zero and includes the metadata. Input in memory is a single batch.
    pub batch_offset: u64,
}

/// Counters for a completed operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowStats {
    /// Decoded rows, before any `filter`.
    pub rows: u64,
    /// Rows that needed the general TOML parser.
    pub general_rows: u64,
    /// Independent tasks.
    pub blocks: u64,
    /// Input windows.
    pub batches: u64,
}

impl RowStats {
    fn add(&mut self, other: Self) {
        self.rows += other.rows;
        self.general_rows += other.general_rows;
        self.blocks += other.blocks;
        self.batches += other.batches;
    }
}

/// Why an operation stopped. Offsets count from the start of the document.
#[derive(Debug)]
#[non_exhaustive]
pub enum RowsError {
    Io(io::Error),
    /// Invalid TOML or a value of the wrong type.
    Toml {
        offset: u64,
        /// Its own span and line can be relative to the failing row.
        error: Error,
    },
    /// Valid text in a layout that cannot be consumed row by row.
    Layout {
        offset: u64,
        message: &'static str,
    },
    /// A callback returned an error. Use `downcast` to get its type back.
    Consumer(BoxError),
}

impl RowsError {
    pub(crate) fn layout(offset: u64, message: &'static str) -> Self {
        Self::Layout { offset, message }
    }
}

impl fmt::Display for RowsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Toml { offset, error } => write!(f, "{} at byte {offset}", error.message()),
            Self::Layout { offset, message } => write!(f, "{message} at byte {offset}"),
            Self::Consumer(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RowsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Toml { error, .. } => Some(error),
            Self::Consumer(error) => Some(error.as_ref()),
            Self::Layout { .. } => None,
        }
    }
}

impl From<io::Error> for RowsError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<RowsError> for io::Error {
    fn from(error: RowsError) -> Self {
        match error {
            RowsError::Io(error) => error,
            RowsError::Consumer(error) => match error.downcast::<Self>() {
                Ok(error) => *error,
                Err(error) => Self::other(error),
            },
            error => Self::new(io::ErrorKind::InvalidData, error),
        }
    }
}

/// How the rows are written, as requested by the caller.
enum Source {
    Tables(String),
    Inline(String),
}

/// The same with a name that has been checked.
enum Shape {
    Tables(Layout),
    Inline(Target),
}

impl Source {
    fn shape(&self) -> Result<Shape, RowsError> {
        match self {
            Self::Tables(name) => Layout::new(name).map(Shape::Tables),
            Self::Inline(path) => Target::parse(path).map(Shape::Inline),
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// The steps that run on the workers, for rows borrowed for `'a`.
/// Implemented by [`Decode`], [`Filter`] and [`Map`].
pub trait Pipeline<'a>: sealed::Sealed + Sync {
    #[doc(hidden)]
    type Row: TomlRow<'a>;
    /// What the next step receives.
    type Item: Send;
    #[doc(hidden)]
    fn apply(&self, row: Self::Row) -> Option<Self::Item>;
}

/// Decode records into the row type `T`.
pub struct Decode<T>(PhantomData<fn() -> T>);

impl<T> sealed::Sealed for Decode<T> {}
impl<'a, T: RowFamily> Pipeline<'a> for Decode<T> {
    type Row = T::Row<'a>;
    type Item = T::Row<'a>;
    #[inline]
    fn apply(&self, row: Self::Row) -> Option<Self::Item> {
        Some(row)
    }
}

/// See [`Rows::filter`].
pub struct Filter<P, F>(P, F);

impl<P, F> sealed::Sealed for Filter<P, F> {}
impl<'a, P, F> Pipeline<'a> for Filter<P, F>
where
    P: Pipeline<'a>,
    F: Fn(&P::Item) -> bool + Sync,
{
    type Row = P::Row;
    type Item = P::Item;
    #[inline]
    fn apply(&self, row: Self::Row) -> Option<Self::Item> {
        self.0.apply(row).filter(&self.1)
    }
}

/// See [`Rows::map`].
pub struct Map<P, F>(P, F);

impl<P, F> sealed::Sealed for Map<P, F> {}
impl<'a, P, U, F> Pipeline<'a> for Map<P, F>
where
    P: Pipeline<'a>,
    U: Send,
    F: Fn(P::Item) -> U + Sync,
{
    type Row = P::Row;
    type Item = U;
    #[inline]
    fn apply(&self, row: Self::Row) -> Option<U> {
        self.0.apply(row).map(&self.1)
    }
}

/// A row pipeline that has not started. Created by [`Parser::rows`] for
/// input in memory and by [`Parser::stream`] for a reader.
#[must_use = "a row pipeline does nothing until a consumer runs it"]
pub struct Rows<S, P> {
    parser: Parser,
    rows: Source,
    source: S,
    pipeline: P,
}

/// A fold waiting for its merge step. See [`Rows::fold`].
#[must_use = "call reduce to run the fold"]
pub struct Fold<S, P, I, F> {
    rows: Rows<S, P>,
    init: I,
    step: F,
}

impl Parser {
    /// Consume the `[[name]]` records of a document in memory. Rows borrow
    /// from the input itself, so results can keep references into it.
    ///
    /// ```
    /// # use shiori_parse::{Parser, TomlRow};
    /// # use serde::Deserialize;
    /// # use std::collections::BTreeMap;
    /// #[derive(Deserialize, TomlRow)]
    /// struct Order<'a> {
    ///     city: &'a str,
    ///     units: u64,
    /// }
    ///
    /// let text = "[[order]]\ncity = 'Kyoto'\nunits = 2\n[[order]]\ncity = 'Kyoto'\nunits = 5\n";
    /// let units: BTreeMap<&str, u64> = Parser::default()
    ///     .rows::<Order>("order", text)
    ///     .fold(BTreeMap::new, |map, _, order| *map.entry(order.city).or_default() += order.units)
    ///     .reduce(|mut a, b| {
    ///         b.into_iter().for_each(|(city, units)| *a.entry(city).or_default() += units);
    ///         a
    ///     })?;
    /// assert_eq!(units["Kyoto"], 7);
    /// # Ok::<(), shiori_parse::RowsError>(())
    /// ```
    pub fn rows<'a, T: RowFamily>(
        &self,
        name: &str,
        input: impl Into<Input<'a>>,
    ) -> Rows<Slice<'a>, Decode<T>> {
        Rows {
            parser: *self,
            rows: Source::Tables(name.to_owned()),
            source: Slice::new(input.into()),
            pipeline: Decode(PhantomData),
        }
    }

    /// Consume the `[[name]]` records of a reader in bounded windows.
    ///
    /// Two windows of [`batch_bytes`](Rows::batch_bytes) are allocated. One
    /// is filled while the other is decoded. The reader runs on a Rayon
    /// worker and needs no buffering of its own. Rows from a slow source such
    /// as a socket arrive when their window is full or the input ends.
    pub fn stream<'r, T: RowFamily>(
        &self,
        name: &str,
        reader: impl io::Read + Send + 'r,
    ) -> Rows<Stream<'r>, Decode<T>> {
        Rows {
            parser: *self,
            rows: Source::Tables(name.to_owned()),
            source: Stream::new(reader),
            pipeline: Decode(PhantomData),
        }
    }

    /// Consume rows written as inline tables in one array of a document in
    /// memory. `path` names the array with its table, such as `Rule.rules`
    /// for `rules = [...]` in `[Rule]`, or only the key in the root table.
    ///
    /// ```
    /// # use shiori_parse::{Parser, TomlRow};
    /// # use serde::Deserialize;
    /// #[derive(Deserialize, TomlRow)]
    /// struct Rule<'a> {
    ///     host: &'a str,
    ///     #[serde(default)]
    ///     ports: Vec<u16>,
    /// }
    ///
    /// let text = "[Rule]\nrules = [\n  { host = 'a.example', ports = [80, 443] },\n  { host = 'b.example' },\n]\n";
    /// let open = Parser::default()
    ///     .inline_rows::<Rule>("Rule.rules", text)
    ///     .filter(|rule| rule.ports.contains(&443))
    ///     .count()?;
    /// assert_eq!(open, 1);
    /// # Ok::<(), shiori_parse::RowsError>(())
    /// ```
    ///
    /// Other keys and tables can surround the array. They are checked before
    /// the first callback, and [`metadata`](Rows::metadata) decodes them.
    /// Rows are only ever read by the generated decoder: there is no general
    /// parser behind it, and `#[parallel(serde)]` rows do not compile here.
    pub fn inline_rows<'a, T: RowFamily>(
        &self,
        path: &str,
        input: impl Into<Input<'a>>,
    ) -> Rows<Slice<'a>, Decode<T>> {
        const {
            assert!(
                <T::Row<'static> as TomlRow<'static>>::DIRECT,
                "inline rows need a generated decoder, without #[parallel(serde)]"
            )
        };
        Rows {
            parser: *self,
            rows: Source::Inline(path.to_owned()),
            source: Slice::new(input.into()),
            pipeline: Decode(PhantomData),
        }
    }

    /// Consume rows written as inline tables from a reader. See
    /// [`inline_rows`](Self::inline_rows) for the path and
    /// [`stream`](Self::stream) for the windows.
    ///
    /// The array has to be the last value of the document. Only blanks and
    /// comments can follow it. Anything else is a
    /// [layout error](RowsError::Layout) after the rows were delivered.
    pub fn inline_stream<'r, T: RowFamily>(
        &self,
        path: &str,
        reader: impl io::Read + Send + 'r,
    ) -> Rows<Stream<'r>, Decode<T>> {
        const {
            assert!(
                <T::Row<'static> as TomlRow<'static>>::DIRECT,
                "inline rows need a generated decoder, without #[parallel(serde)]"
            )
        };
        Rows {
            parser: *self,
            rows: Source::Inline(path.to_owned()),
            source: Stream::new(reader),
            pipeline: Decode(PhantomData),
        }
    }
}

impl<P> Rows<Stream<'_>, P> {
    /// Bytes per read window, 8 MiB by default. The metadata together with
    /// the first header has to fit, and so does each row with the comments
    /// that follow it. If more than a window is left unfinished, the
    /// operation stops with a [layout error](RowsError::Layout).
    pub fn batch_bytes(mut self, bytes: usize) -> Self {
        self.source.batch = bytes.max(1);
        self
    }

    /// Decode the text before the first record, then continue with the rows.
    /// The row array itself is not visible to `M`.
    pub fn metadata<M: DeserializeOwned>(mut self) -> Result<(M, Self), RowsError> {
        let shape = self.rows.shape()?;
        let metadata = self.source.metadata(&shape, |table| metadata(table))?;
        Ok((metadata, self))
    }
}

impl<'a, P> Rows<Slice<'a>, P> {
    /// Decode the text before the first record, then continue with the rows.
    /// For an inline array this includes the text after it. The result can
    /// borrow from the input. The row array itself is not visible to `M`.
    pub fn metadata<M: Deserialize<'a>>(mut self) -> Result<(M, Self), RowsError> {
        let shape = self.rows.shape()?;
        let metadata = metadata(self.source.metadata(self.parser, &shape)?)?;
        Ok((metadata, self))
    }
}

fn metadata<'a, M: Deserialize<'a>>(table: DeTable<'a>) -> Result<M, RowsError> {
    let table = toml::Spanned::new(0..0, table);
    M::deserialize(toml::Deserializer::from(table)).map_err(|error| RowsError::Toml {
        offset: error.span().map_or(0, |span| span.start as u64),
        error,
    })
}

// Both sources offer the same operators. They differ in one place: a stream
// lends every row for a new lifetime, input in memory for a fixed one.
macro_rules! operators {
    ($source:ty, [$($param:tt)*], $rows:lifetime, [$($each:tt)*]) => {
        impl<$($param)*, P: $($each)* Pipeline<$rows>> Rows<$source, P> {
            /// Keep the rows for which `keep` returns true. Runs on the
            /// workers, before anything is stored for an ordered consumer.
            pub fn filter<F>(self, keep: F) -> Rows<$source, Filter<P, F>>
            where
                F: $($each)* Fn(&<P as Pipeline<$rows>>::Item) -> bool + Sync,
            {
                let Rows { parser, rows, source, pipeline } = self;
                Rows { parser, rows, source, pipeline: Filter(pipeline, keep) }
            }

            /// Transform each row on the workers. Put expensive work here
            /// to run it in parallel in front of an ordered consumer.
            pub fn map<U, F>(self, transform: F) -> Rows<$source, Map<P, F>>
            where
                U: Send,
                F: $($each)* Fn(<P as Pipeline<$rows>>::Item) -> U + Sync,
            {
                let Rows { parser, rows, source, pipeline } = self;
                Rows { parser, rows, source, pipeline: Map(pipeline, transform) }
            }

            /// Visit rows in source order on the calling thread. `visit` can
            /// change external state and need not be `Send`.
            ///
            /// Workers decode a bounded number of blocks ahead. The calling
            /// thread decodes as well whenever the next block is not ready.
            pub fn for_each_ordered<F>(self, mut visit: F) -> Result<RowStats, RowsError>
            where
                F: $($each)* FnMut(RowContext, <P as Pipeline<$rows>>::Item),
            {
                self.try_for_each_ordered(move |context, row| {
                    visit(context, row);
                    Ok(())
                })
            }

            /// Like `for_each_ordered`, and stop at the first error. No later
            /// row is visited.
            pub fn try_for_each_ordered<F>(self, mut visit: F) -> Result<RowStats, RowsError>
            where
                F: $($each)* FnMut(
                    RowContext,
                    <P as Pipeline<$rows>>::Item,
                ) -> Result<(), BoxError>,
            {
                let shape = self.rows.shape()?;
                let decoder = Decoder { shape: &shape, pipeline: &self.pipeline };
                let mut stats = RowStats::default();
                self.source.drive(self.parser, &shape, |work: Work<'_>, batch_offset| {
                    let context = RowContext { batch_offset };
                    decoder.ordered(work, &mut stats, |row| visit(context, row))
                })?;
                Ok(stats)
            }

            /// Visit rows on all workers in no particular order. Each block
            /// is decoded and consumed in one pass without storing its rows.
            pub fn par_for_each<F>(self, visit: F) -> Result<RowStats, RowsError>
            where
                F: $($each)* Fn(RowContext, <P as Pipeline<$rows>>::Item) + Sync,
            {
                self.try_par_for_each(move |context, row| {
                    visit(context, row);
                    Ok(())
                })
            }

            /// Like `par_for_each`, and start no further block after an
            /// error. If several blocks fail, returns one of their errors.
            pub fn try_par_for_each<F>(self, visit: F) -> Result<RowStats, RowsError>
            where
                F: $($each)* Fn(
                    RowContext,
                    <P as Pipeline<$rows>>::Item,
                ) -> Result<(), BoxError> + Sync,
            {
                let fold = self.try_fold(|| (), move |(), context, row| visit(context, row));
                Ok(fold.run(|(), ()| ())?.1)
            }

            /// Accumulate rows locally on each worker. `init` creates an
            /// accumulator per task, and `step` updates it in place with
            /// each row. Nothing runs before [`Fold::reduce`].
            pub fn fold<A, I, F>(
                self,
                init: I,
                step: F,
            ) -> Fold<
                $source,
                P,
                I,
                impl $($each)* Fn(
                    &mut A,
                    RowContext,
                    <P as Pipeline<$rows>>::Item,
                ) -> Result<(), BoxError> + Sync,
            >
            where
                A: Send,
                I: Fn() -> A + Sync,
                F: $($each)* Fn(&mut A, RowContext, <P as Pipeline<$rows>>::Item) + Sync,
            {
                self.try_fold(init, move |acc: &mut A, context, row| {
                    step(acc, context, row);
                    Ok(())
                })
            }

            /// Like `fold`, with a step that can fail.
            pub fn try_fold<A, I, F>(self, init: I, step: F) -> Fold<$source, P, I, F>
            where
                A: Send,
                I: Fn() -> A + Sync,
                F: $($each)* Fn(
                    &mut A,
                    RowContext,
                    <P as Pipeline<$rows>>::Item,
                ) -> Result<(), BoxError> + Sync,
            {
                Fold { rows: self, init, step }
            }

            /// Count the rows that pass all filters. Every row is still
            /// decoded and checked.
            pub fn count(self) -> Result<u64, RowsError> {
                self.fold(|| 0, |n, _, _| *n += 1).reduce(|a: u64, b| a + b)
            }
        }

        impl<$($param)*, P, A, I, F> Fold<$source, P, I, F>
        where
            P: $($each)* Pipeline<$rows>,
            A: Send,
            I: Fn() -> A + Sync,
            F: $($each)* Fn(
                &mut A,
                RowContext,
                <P as Pipeline<$rows>>::Item,
            ) -> Result<(), BoxError> + Sync,
        {
            /// Run the fold and merge the partial results of neighboring
            /// blocks. The left argument always precedes the right one in
            /// the source, so `merge` has to be associative but need not be
            /// commutative. Without rows this returns `init()`.
            ///
            /// The number of partial results depends on scheduling. Merging
            /// `init()` with another value must not change that value.
            pub fn reduce<M: Fn(A, A) -> A + Sync>(self, merge: M) -> Result<A, RowsError> {
                Ok(self.run(merge)?.0)
            }

            fn run(self, merge: impl Fn(A, A) -> A + Sync) -> Result<(A, RowStats), RowsError> {
                let Self { rows, init, step } = self;
                let shape = rows.rows.shape()?;
                let decoder = Decoder { shape: &shape, pipeline: &rows.pipeline };
                let (mut total, mut stats) = (None, RowStats::default());
                rows.source.drive(rows.parser, &shape, |work: Work<'_>, batch_offset| {
                    let context = RowContext { batch_offset };
                    let output = (&mut total, &mut stats);
                    decoder.unordered(work, context, output, &init, &step, &merge)
                })?;
                Ok((total.unwrap_or_else(init), stats))
            }
        }
    };
}

operators!(Slice<'a>, ['a], 'a, []);
operators!(Stream<'r>, ['r], 'row, [for<'row>]);
