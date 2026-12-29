//! Strict subset: returning None always means "let the full grammar decide".
//! No token is silently ignored. A field succeeds only at a checked delimiter.
use crate::Datetime;
use memchr::memchr;
use serde::Deserialize;

pub trait TomlRow<'de>: Deserialize<'de> + Send {
    #[doc(hidden)]
    fn read(cursor: &mut Cursor<'de>) -> Option<Self>;
}

#[derive(Clone, Copy)]
pub struct Cursor<'a> {
    rest: &'a str,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Self { rest: s }
    }
    pub(crate) fn done(&self) -> bool {
        self.rest.is_empty()
    }

    #[inline]
    pub fn eat(&mut self, s: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(s)?;
        Some(())
    }

    #[inline]
    fn horizontal(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    pub(crate) fn whitespace(&mut self) {
        loop {
            self.rest = self.rest.trim_start_matches([' ', '\t', '\n']);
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

    /// The unordered branch only accepts bare ASCII keys.
    pub fn key(&mut self) -> Option<&'a str> {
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
        Some(key)
    }

    #[inline]
    pub fn value<T: Field<'a>>(&mut self) -> Option<T> {
        T::read(self)
    }

    fn scalar(&mut self) -> &'a str {
        let n = self
            .rest
            .as_bytes()
            .iter()
            .position(|b| matches!(b, b',' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'#'))
            .unwrap_or(self.rest.len());
        let (raw, rest) = self.rest.split_at(n);
        self.rest = rest;
        raw
    }
}

#[inline]
fn clean(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| (b >= 32 && b != 127) || b == b'\t')
}

pub trait Field<'a>: Sized {
    fn read(c: &mut Cursor<'a>) -> Option<Self>;
}

impl<'a: 's, 's> Field<'a> for &'s str {
    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let quote = *c.rest.as_bytes().first()?;
        if !matches!(quote, b'"' | b'\'') {
            return None;
        }
        let s = &c.rest[1..];
        let end = memchr(quote, s.as_bytes())?;
        let text = &s[..end];
        let forbidden = if quote == b'"' { b'\\' } else { 0 };
        if !text
            .as_bytes()
            .iter()
            .all(|&b| b != forbidden && (b == b'\t' || (b >= 32 && b != 127)))
        {
            return None;
        }
        c.rest = &s[end + 1..];
        Some(text)
    }
}

impl<'a> Field<'a> for String {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        Some(c.value::<&str>()?.to_owned())
    }
}

impl<'a> Field<'a> for bool {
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

fn decimal(s: &str) -> bool {
    !s.is_empty()
        && (s.len() == 1 || !s.starts_with('0'))
        && s.as_bytes().iter().all(u8::is_ascii_digit)
}

macro_rules! integers {
    ($($t:ty),*) => { $(impl<'a> Field<'a> for $t {
        #[inline]
        fn read(c: &mut Cursor<'a>) -> Option<Self> {
            let raw = c.scalar();
            let digits = raw.strip_prefix(['-', '+']).unwrap_or(raw);
            if digits.len() > 1 && digits.starts_with('0') { return None; }
            raw.parse().ok()
        }
    })* };
}
integers!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl<'a> Field<'a> for f64 {
    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let raw = c.scalar();
        let (whole, part) = raw
            .strip_prefix(['-', '+'])
            .unwrap_or(raw)
            .split_once('.')?;
        if !decimal(whole) || part.is_empty() || !part.as_bytes().iter().all(u8::is_ascii_digit) {
            return None;
        }
        raw.parse::<f64>().ok().filter(|v| v.is_finite())
    }
}

impl<'a> Field<'a> for f32 {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        Some(c.value::<f64>()? as f32)
    }
}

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
        Some(Self {
            date: Some(c.value()?),
            time: None,
            offset: None,
        })
    }
}

impl<'a, T: Field<'a>> Field<'a> for Option<T> {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        c.value().map(Some)
    }
}

impl<'a, T: Field<'a>> Field<'a> for Vec<T> {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        c.eat("[")?;
        c.whitespace();
        let mut values = Vec::new();
        while c.eat("]").is_none() {
            values.push(c.value()?);
            c.whitespace();
            if c.eat("]").is_some() {
                break;
            }
            c.eat(",")?;
            c.whitespace();
        }
        Some(values)
    }
}

impl<'a, T: Field<'a>, const N: usize> Field<'a> for [T; N] {
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        c.eat("[")?;
        c.whitespace();
        let mut values = [const { None }; N];
        for (i, slot) in values.iter_mut().enumerate() {
            if i != 0 {
                c.eat(",")?;
                c.whitespace();
            }
            *slot = Some(c.value()?);
            c.whitespace();
        }
        if N > 0 && c.eat(",").is_some() {
            c.whitespace();
        }
        c.eat("]")?;
        Some(values.map(Option::unwrap))
    }
}
