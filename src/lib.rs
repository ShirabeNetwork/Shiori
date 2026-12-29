#![doc = include_str!("../CRATES.md")]
#![cfg_attr(doctest, doc = include_str!("../README.md"))]
#![cfg_attr(doctest, doc = include_str!("../readme_zh.md"))]
#![forbid(unsafe_code)]

// Derived code names the crate by its public path, also in unit tests.
#[cfg(test)]
extern crate self as shiori_parse;

mod decode;
mod inline;
mod quoted;
mod row;
pub mod rows;
mod split;
mod value;

pub use row::{RowFamily, TomlRow};
pub use rows::{RowContext, RowStats, Rows, RowsError};
use serde::Deserialize;
pub use shiori_parse_derive::{TomlDecode, TomlRow};
use std::ops::Range;
pub use toml::{Table, Value, de::Error, value::Datetime};

#[doc(hidden)]
pub mod __private {
    pub use crate::decode::{rows, serde_rows, tables};
    pub use crate::inline::{InlineRows, array, inline};
    pub use crate::row::{Cursor, Field};
    pub use crate::value::{Fault, Unknown, take_table};
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Path {
    /// Generated decoder, including the flat array decoder.
    Direct,
    /// One or more blocks used the general TOML grammar.
    BlockParser,
    /// Independently parsed maps merged without conflicting keys.
    Tables,
    /// Parsed the original, unsplit input.
    Reference,
}

#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub path: Path,
    /// Number of successfully decoded blocks, including the final one.
    pub blocks: usize,
    /// Blocks parsed using the toml crate, excluding metadata outside the selected field.
    pub general_blocks: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Parser {
    block_bytes: usize,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            block_bytes: 256 * 1024,
        }
    }
}

impl Parser {
    /// Target partition size. Actual cuts are made at candidate delimiters.
    pub fn block_bytes(mut self, bytes: usize) -> Self {
        self.block_bytes = bytes.max(1);
        self
    }

    pub fn parse_str<'de, T: TomlDecode<'de>>(&self, input: &'de str) -> Result<(T, Stats), Error> {
        self.decode(Input::Text(input))
    }

    /// On a successful fast path, workers validate UTF-8 in their own blocks.
    pub fn parse_slice<'de, T: TomlDecode<'de>>(
        &self,
        input: &'de [u8],
    ) -> Result<(T, Stats), Error> {
        self.decode(Input::Bytes(input))
    }

    fn decode<'de, T: TomlDecode<'de>>(&self, input: Input<'de>) -> Result<(T, Stats), Error> {
        T::try_decode(input, *self)
    }
}

pub fn from_str<'de, T: TomlDecode<'de>>(s: &'de str) -> Result<T, Error> {
    Parser::default().parse_str(s).map(|p| p.0)
}

pub fn from_slice<'de, T: TomlDecode<'de>>(s: &'de [u8]) -> Result<T, Error> {
    Parser::default().parse_slice(s).map(|p| p.0)
}

/// A borrowed document. `Text` skips the UTF-8 check that `Bytes` needs.
#[derive(Clone, Copy)]
pub enum Input<'a> {
    Text(&'a str),
    Bytes(&'a [u8]),
}

impl<'a> From<&'a str> for Input<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a String> for Input<'a> {
    fn from(text: &'a String) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a [u8]> for Input<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a> From<&'a Vec<u8>> for Input<'a> {
    fn from(bytes: &'a Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a, const N: usize> From<&'a [u8; N]> for Input<'a> {
    fn from(bytes: &'a [u8; N]) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a> Input<'a> {
    fn bytes(self) -> &'a [u8] {
        match self {
            Self::Text(s) => s.as_bytes(),
            Self::Bytes(b) => b,
        }
    }

    /// Everything before an ASCII boundary.
    fn until(self, end: usize) -> Self {
        match self {
            Self::Text(s) => Self::Text(&s[..end]),
            Self::Bytes(b) => Self::Bytes(&b[..end]),
        }
    }

    fn text(self, range: Range<usize>) -> Option<&'a str> {
        match self {
            Self::Text(s) => s.get(range),
            Self::Bytes(b) => simdutf8::basic::from_utf8(b.get(range)?).ok(),
        }
    }
}

/// A root document with a decoding plan selected by its type.
pub trait TomlDecode<'de>: Deserialize<'de> {
    #[doc(hidden)]
    fn try_decode(input: Input<'de>, parser: Parser) -> Result<(Self, Stats), Error>;
}

/// An ordered collection that keeps each worker's allocation. Converting
/// to Vec is optional. Iteration follows source order, not completion order.
#[derive(Debug, Clone)]
pub struct Chunks<T>(Vec<Vec<T>>);

impl<T> Default for Chunks<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Chunks<T> {
    pub fn len(&self) -> usize {
        self.0.iter().map(Vec::len).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Vec::is_empty)
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.0.iter().flatten()
    }
    pub fn as_chunks(&self) -> &[Vec<T>] {
        &self.0
    }
    pub fn into_vec(mut self) -> Vec<T> {
        if self.0.len() == 1 {
            return self.0.pop().unwrap();
        }
        let mut result = Vec::with_capacity(self.len());
        for v in self.0 {
            result.extend(v);
        }
        result
    }
}

impl<T> From<Chunks<T>> for Vec<T> {
    fn from(v: Chunks<T>) -> Self {
        v.into_vec()
    }
}

impl<T> IntoIterator for Chunks<T> {
    type Item = T;
    type IntoIter = std::iter::Flatten<std::vec::IntoIter<Vec<T>>>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().flatten()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Chunks<T> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Vec::deserialize(de).map(|v| Self(vec![v]))
    }
}
