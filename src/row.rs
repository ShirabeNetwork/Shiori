//! Field readers for the generated decoders. The caller checks delimiters.
use crate::Datetime;
use crate::value::{self, Fault};
use memchr::memchr;
use serde::Deserialize;
use std::borrow::Cow;

/// One record of a large array of tables. Derive it next to
/// `serde::Deserialize`. An unsupported value stops direct decoding.
///
/// Fields can be booleans, integers, floats, `&str`, `String`, `Cow<str>`, local dates,
/// `Option`, `Vec` and fixed arrays of these. Mark the struct
/// `#[parallel(serde)]` to use its Serde implementation for every record.
/// That allows nested tables, `Spanned` values and any Serde attribute.
pub trait TomlRow<'de>: Deserialize<'de> + Send {
    /// Whether `read` can succeed.
    #[doc(hidden)]
    const DIRECT: bool = true;

    #[doc(hidden)]
    fn read(cursor: &mut Cursor<'de>) -> Option<Self>;

    /// Read `{ ... }`. Generated together with `read`.
    #[doc(hidden)]
    fn read_inline(cursor: &mut Cursor<'de>) -> Result<Self, Fault> {
        Err(cursor.fault("this row type has no generated decoder"))
    }
}

/// Names a row type independently of the lifetime it borrows for, so that
/// `stream::<Item>` can lend an `Item<'_>` from each window in turn.
/// `#[derive(TomlRow)]` implements it.
pub trait RowFamily {
    type Row<'a>: TomlRow<'a>;
}

#[derive(Clone, Copy)]
pub struct Cursor<'a> {
    pub(crate) rest: &'a str,
    /// Open arrays and inline tables whose type can contain itself.
    pub(crate) depth: u8,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Self { rest: s, depth: 0 }
    }
    pub(crate) fn done(&self) -> bool {
        self.rest.is_empty()
    }
    pub(crate) fn remaining(&self) -> usize {
        self.rest.len()
    }

    #[inline]
    pub fn eat(&mut self, s: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(s)?;
        Some(())
    }

    #[inline]
    fn skip(&mut self, class: impl Fn(u8) -> bool) {
        let bytes = self.rest.as_bytes();
        let n = bytes.iter().take_while(|&&b| class(b)).count();
        self.rest = &self.rest[n..];
    }

    #[inline]
    pub(crate) fn horizontal(&mut self) {
        self.skip(|b| matches!(b, b' ' | b'\t'));
    }

    #[inline]
    pub(crate) fn whitespace(&mut self) {
        loop {
            self.skip(|b| matches!(b, b' ' | b'\t' | b'\n'));
            if self.eat("\r\n").is_none() {
                break;
            }
        }
    }

    pub(crate) fn trivia(&mut self) -> Option<()> {
        loop {
            self.whitespace();
            if !self.rest.starts_with('#') {
                return Some(());
            }
            self.line_end()?;
        }
    }

    #[inline]
    pub fn line_end(&mut self) -> Option<()> {
        if self.eat("\n").is_some() {
            return Some(());
        }
        self.horizontal();
        if self.rest.starts_with('#') {
            let b = self.rest.as_bytes();
            let end = memchr(b'\n', b).unwrap_or(b.len());
            let text = if end < b.len() && b.get(end.wrapping_sub(1)) == Some(&b'\r') {
                &b[..end - 1]
            } else {
                &b[..end]
            };
            if !clean(text) {
                return None;
            }
            self.rest = &self.rest[end..];
        }
        if self.done() {
            return Some(());
        }
        self.eat("\n").or_else(|| self.eat("\r\n"))
    }

    pub fn end_of_row(&mut self) -> Option<bool> {
        self.trivia()?;
        Some(self.done() || self.rest.starts_with('['))
    }

    /// Only canonical line starts are block anchors. Other spellings may
    /// still occur within a block, where the previous row proves the start.
    #[inline]
    pub(crate) fn row_header(&mut self, header: &str) -> Option<()> {
        if self.eat(header).is_some() {
            return Some(());
        }
        let name = &header[2..header.len() - 2];
        self.eat("[[")?;
        self.horizontal();
        if let Some(&quote @ (b'"' | b'\'')) = self.rest.as_bytes().first() {
            if self.rest.as_bytes().starts_with(&[quote; 3])
                || self.value::<Cow<'a, str>>()? != name
            {
                return None;
            }
        } else {
            self.eat(name)?;
        }
        self.horizontal();
        self.eat("]]")
    }

    /// A canonical assignment can still have padding before the value.
    #[inline]
    pub fn assignment(&mut self, prefix: &str) -> bool {
        if self.eat(prefix).is_none() {
            return false;
        }
        if self.rest.starts_with([' ', '\t']) {
            self.horizontal();
        }
        true
    }

    /// Quoted keys are single-line strings. Only unescaping needs storage.
    pub fn key(&mut self) -> Option<Cow<'a, str>> {
        if let Some(&quote @ (b'"' | b'\'')) = self.rest.as_bytes().first() {
            if self.rest.as_bytes().starts_with(&[quote; 3]) {
                return None;
            }
            let key = self.value()?;
            self.horizontal();
            self.eat("=")?;
            self.horizontal();
            return Some(key);
        }
        let n = self
            .rest
            .as_bytes()
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
        if n == 0 {
            return None;
        }
        let (key, rest) = self.rest.split_at(n);
        self.rest = rest;
        self.horizontal();
        self.eat("=")?;
        self.horizontal();
        Some(Cow::Borrowed(key))
    }

    #[inline]
    pub fn value<T: Field<'a>>(&mut self) -> Option<T> {
        T::read(self)
    }

    /// Up to 18 decimal digits, which always fit in an `i64`. The caller
    /// checks what follows, so a longer number is never cut short.
    #[inline]
    fn digits(&mut self) -> (i64, usize) {
        let mut value = 0;
        let mut n = 0;
        for &b in self.rest.as_bytes().iter().take(18) {
            if !b.is_ascii_digit() {
                break;
            }
            value = value * 10 + i64::from(b - b'0');
            n += 1;
        }
        self.rest = &self.rest[n..];
        (value, n)
    }

    /// Whole digits without a redundant leading zero.
    #[inline]
    fn whole(&mut self) -> Option<(i64, usize)> {
        let zero = self.rest.starts_with('0');
        let (value, n) = self.digits();
        (n == 1 || (n > 1 && !zero)).then_some((value, n))
    }

    #[inline]
    fn negative(&mut self) -> bool {
        let negative = self.rest.starts_with('-');
        if negative || self.rest.starts_with('+') {
            self.rest = &self.rest[1..];
        }
        negative
    }

    fn scalar(&mut self) -> &'a str {
        let n = self
            .rest
            .as_bytes()
            .iter()
            .position(|b| matches!(b, b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n' | b'#'))
            .unwrap_or(self.rest.len());
        let (raw, rest) = self.rest.split_at(n);
        self.rest = rest;
        raw
    }
}

/// Comments can be long. Without an early exit inside a chunk, the check
/// compiles to vector instructions.
#[inline]
pub(crate) fn clean(bytes: &[u8]) -> bool {
    let printable = |b: u8| ((b >= 32) & (b != 127)) | (b == b'\t');
    bytes
        .chunks(256)
        .all(|chunk| chunk.iter().fold(true, |ok, &b| ok & printable(b)))
}

/// Length of a single-line string that needs no unescaping, up to its closing
/// quote. Tests eight bytes at once. Within a word, a carry can only mark
/// bytes after a real match, so the first mark is always exact.
#[inline]
fn plain_text(s: &[u8], quote: u8) -> Option<usize> {
    const ONES: u64 = u64::MAX / 255;
    const HIGH: u64 = ONES << 7;
    // A literal string has no escapes. Looking for its quote twice is free.
    let escape = if quote == b'"' { b'\\' } else { quote };
    let below = |word: u64, limit: u8| word.wrapping_sub(ONES * u64::from(limit)) & !word;
    let equal = |word: u64, byte: u8| below(word ^ (ONES * u64::from(byte)), 1);
    let mut at = 0;
    while let Some(word) = s[at..].first_chunk() {
        let word = u64::from_le_bytes(*word);
        let marks = equal(word, quote) | equal(word, escape) | equal(word, 127) | below(word, b' ');
        let marks = marks & HIGH;
        if marks == 0 {
            at += 8;
            continue;
        }
        at += marks.trailing_zeros() as usize / 8;
        match s[at] {
            b if b == quote => return Some(at),
            b'\t' => at += 1,
            _ => return None,
        }
    }
    loop {
        match *s.get(at)? {
            b if b == quote => return Some(at),
            b if b == escape || b == 127 || (b < b' ' && b != b'\t') => return None,
            _ => at += 1,
        }
    }
}

pub trait Field<'a>: Sized {
    /// Completes "expected ..." in an error message.
    const EXPECTED: &'static str = "a value of the field's type";

    /// The caller checks the delimiter after the value.
    fn read(c: &mut Cursor<'a>) -> Option<Self>;

    /// Like `read`, but check the delimiter and explain a failure.
    #[inline]
    fn take(c: &mut Cursor<'a>) -> Result<Self, Fault> {
        c.exact(Self::EXPECTED)
    }
}

impl<'a: 's, 's> Field<'a> for &'s str {
    #[inline]
    fn take(c: &mut Cursor<'a>) -> Result<Self, Fault> {
        value::take_borrowed(c)
    }

    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let quote = *c.rest.as_bytes().first()?;
        if !matches!(quote, b'"' | b'\'') {
            return None;
        }
        let s = &c.rest[1..];
        let end = plain_text(s.as_bytes(), quote)?;
        if end == 0 && s.as_bytes().get(1) == Some(&quote) {
            let (Cow::Borrowed(text), next) = crate::quoted::decode(c.rest)? else {
                return None;
            };
            c.rest = &c.rest[next..];
            return Some(text);
        }
        let text = &s[..end];
        c.rest = &s[end + 1..];
        Some(text)
    }
}

impl<'a: 's, 's> Field<'a> for Cow<'s, str> {
    const EXPECTED: &'static str = "a string";

    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let quote = *c.rest.as_bytes().first()?;
        if !c.rest.as_bytes().starts_with(&[quote; 3])
            && let Some(text) = c.value::<&str>()
        {
            return Some(Cow::Borrowed(text));
        }
        let (text, next) = crate::quoted::decode(c.rest)?;
        c.rest = &c.rest[next..];
        Some(text)
    }
}

impl<'a> Field<'a> for String {
    const EXPECTED: &'static str = "a string";

    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        Some(c.value::<Cow<'a, str>>()?.into_owned())
    }
}

impl<'a> Field<'a> for bool {
    const EXPECTED: &'static str = "a boolean";

    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        if c.eat("true").is_some() {
            Some(true)
        } else {
            c.eat("false")?;
            Some(false)
        }
    }
}

mod numbers;

// Fixed-width local dates are common in bulk exports. Validate all eight
// digits together before arithmetic. The caller still checks the delimiter.
impl<'a> Field<'a> for toml::value::Date {
    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let b = c.rest.as_bytes().first_chunk::<10>()?;
        let digits = [b[0], b[1], b[2], b[3], b[5], b[6], b[8], b[9]];
        if b[4] != b'-' || b[7] != b'-' || !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let pair = |i: usize| (digits[i] - b'0') * 10 + (digits[i + 1] - b'0');
        let year = u16::from(pair(0)) * 100 + u16::from(pair(2));
        let month = pair(4);
        let day = pair(6);
        let max_day = match month {
            2 => {
                28 + u8::from(
                    year.is_multiple_of(4)
                        && (!year.is_multiple_of(100) || year.is_multiple_of(400)),
                )
            }
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => return None,
        };
        if day == 0 || day > max_day {
            return None;
        }
        c.rest = &c.rest[10..];
        Some(Self { year, month, day })
    }
}

impl<'a> Field<'a> for Datetime {
    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let start = c.rest;
        if let Some(date) = c.value::<toml::value::Date>() {
            let space = matches!(c.rest.as_bytes(), [b' ', b'0'..=b'9', ..]);
            if !space && !c.rest.starts_with(['T', 't']) {
                return Some(Self {
                    date: Some(date),
                    time: None,
                    offset: None,
                });
            }
            if space {
                c.eat(" ")?;
            }
        }
        c.scalar();
        start[..start.len() - c.rest.len()].parse().ok()
    }
}

impl<'a, T: Field<'a>> Field<'a> for Option<T> {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        c.value().map(Some)
    }

    #[inline]
    fn take(c: &mut Cursor<'a>) -> Result<Self, Fault> {
        T::take(c).map(Some)
    }
}

impl<'a, T: Field<'a>> Field<'a> for Vec<T> {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        Self::take(c).ok()
    }

    fn take(c: &mut Cursor<'a>) -> Result<Self, Fault> {
        value::take_vec(c)
    }
}

impl<'a, T: Field<'a>, const N: usize> Field<'a> for [T; N] {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        Self::take(c).ok()
    }

    #[inline]
    fn take(c: &mut Cursor<'a>) -> Result<Self, Fault> {
        value::take_array(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read<'a, T: Field<'a>>(s: &'a str) -> Option<T> {
        let mut c = Cursor::new(s);
        let value = c.value();
        value.filter(|_| c.line_end().is_some() && c.done())
    }

    #[test]
    fn plain_strings_match_a_bytewise_check_at_every_position() {
        for quote in ['"', '\''] {
            for len in 0..20 {
                for at in 0..=len {
                    for c in (0..=255).map(char::from).chain(['雪', '🍅']) {
                        let text = format!("{}{c}{}", "a".repeat(at), "b\u{80}".repeat(len - at));
                        let input = format!("{quote}{text}{quote}");
                        let special = text.contains(quote)
                            || (quote == '"' && c == '\\')
                            || (c != '\t' && c.is_ascii_control());
                        let got = read::<&str>(&input);
                        assert_eq!(got, (!special).then_some(text.as_str()), "{input:?}");
                        if !text.contains(quote) {
                            assert_eq!(read::<&str>(&input[..input.len() - 1]), None);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn direct_numbers_match_the_standard_parser() {
        let mut seed = 1u64;
        for i in 0..200_000u32 {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            let value = seed >> (i % 64);
            let text = value.to_string();
            assert_eq!(read::<u64>(&text), Some(value));
            let signed = value as i64;
            assert_eq!(read::<i64>(&signed.to_string()), Some(signed));
            assert_eq!(read::<i16>(&signed.to_string()), i16::try_from(signed).ok());
            for point in 1..text.len() {
                let decimal = format!("-{}.{}", &text[..point], &text[point..]);
                let want: f64 = decimal.parse().unwrap();
                assert_eq!(
                    read::<f64>(&decimal).map(f64::to_bits),
                    Some(want.to_bits())
                );
            }
        }
        let bits = |s| read::<f64>(s).map(f64::to_bits);
        assert_eq!(bits("-0.0"), Some((-0.0f64).to_bits()));
        assert_eq!(bits("+1.50"), Some(1.5f64.to_bits()));
        for (raw, value) in [
            ("1_0", 10),
            ("0x1", 1),
            ("0xDE_AD", 0xDEAD),
            ("0b10_00", 8),
            ("0o77", 63),
        ] {
            assert_eq!(read::<i64>(raw), Some(value));
        }
        for other in [
            "", "-", "01", "+", "1__0", "0x_1", "1e3", "--1", "1.5", "1 2",
        ] {
            assert_eq!(read::<i64>(other), None, "{other}");
        }
        for other in [
            "1e", "01.5", ".5", "1.", "1.e3", "1.5__0", "Inf", "1.5.5", "-.5",
        ] {
            assert_eq!(read::<f64>(other), None, "{other}");
        }
        for (raw, value) in [
            ("1", 1.0),
            ("1.5e3", 1500.),
            ("1.5_0", 1.5),
            ("+inf", f64::INFINITY),
        ] {
            assert_eq!(read::<f64>(raw), Some(value));
        }
        assert_eq!(read::<u8>("-1"), None);
        assert_eq!(read::<u8>("256"), None);
        assert_eq!(read::<i64>("9223372036854775808"), None);
        assert_eq!(read::<u64>("18446744073709551615"), Some(u64::MAX));
    }
}
