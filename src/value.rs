//! The complete value grammar for generated inline-table decoders.
//!
//! `Field::read` returns a value or nothing. `Field::take` also explains what
//! is wrong. No general parser runs behind it, so each error, and the check of
//! members that the row type does not name, has to come from here.
use crate::row::{Cursor, Field};
use std::{borrow::Cow, collections::BTreeMap, fmt};
use toml::value::{Datetime, Time};

/// Deeper nesting is rejected instead of exhausting the stack.
const MAX_DEPTH: u8 = 80;

/// Why direct decoding stopped. One word, so that `Result<T, Fault>` stays
/// cheap to return from every field.
pub struct Fault(Box<(usize, Cow<'static, str>)>);

impl Fault {
    /// Bytes left in the decoded text at the point of failure.
    pub(crate) fn remaining(&self) -> usize {
        self.0.0
    }

    pub(crate) fn message(&self) -> &str {
        &self.0.1
    }
}

impl fmt::Debug for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({} bytes left)", self.message(), self.remaining())
    }
}

impl<'a> Cursor<'a> {
    #[cold]
    pub(crate) fn fault(&self, message: impl Into<Cow<'static, str>>) -> Fault {
        Fault(Box::new((self.remaining(), message.into())))
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.rest.as_bytes().first().copied()
    }

    /// Consume one ASCII byte.
    #[inline]
    pub(crate) fn punct(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.rest = &self.rest[1..];
        }
        found
    }

    /// Whitespace, newlines and comments between tokens.
    #[inline]
    pub(crate) fn gap(&mut self) -> Result<(), Fault> {
        self.punct(b' ');
        if matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r' | b'#')) {
            return self.wide_gap();
        }
        Ok(())
    }

    fn wide_gap(&mut self) -> Result<(), Fault> {
        self.trivia()
            .ok_or_else(|| self.fault("invalid character in a comment"))
    }

    /// Whether a value can end here. `true` is also the start of `truest`.
    #[inline]
    fn delimited(&self) -> bool {
        matches!(
            self.peek(),
            None | Some(b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r' | b'#')
        )
    }

    #[inline]
    fn quick<T: Field<'a>>(&mut self) -> Option<T> {
        let start = *self;
        let value = T::read(self).filter(|_| self.delimited());
        if value.is_none() {
            *self = start;
        }
        value
    }

    /// The error for a value that does not have the wanted type. If it is not
    /// TOML at all, that is the better explanation.
    #[cold]
    fn mismatch(&self, expected: &str) -> Fault {
        let mut scan = *self;
        match scan.skip_value() {
            Ok(found) => self.fault(format!("found {found}, expected {expected}")),
            Err(fault) => fault,
        }
    }

    fn nested<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T, Fault>) -> Result<T, Fault> {
        if self.depth == MAX_DEPTH {
            return Err(self.fault("values are nested too deeply"));
        }
        self.depth += 1;
        let result = run(self);
        self.depth -= 1;
        result
    }

    /// `[`, elements with optional trailing comma, `]`.
    #[inline]
    fn items(&mut self, mut item: impl FnMut(&mut Self) -> Result<(), Fault>) -> Result<(), Fault> {
        if !self.punct(b'[') {
            return Err(self.mismatch("an array"));
        }
        self.gap()?;
        while !self.punct(b']') {
            item(self)?;
            self.gap()?;
            if self.punct(b',') {
                self.gap()?;
            } else if self.punct(b']') {
                break;
            } else {
                return Err(self.fault("expected `,` or `]`"));
            }
        }
        Ok(())
    }

    /// Enter an inline table. Returns whether it has a first member.
    #[inline]
    pub fn open(&mut self) -> Result<bool, Fault> {
        if !self.punct(b'{') {
            return Err(self.mismatch("an inline table"));
        }
        self.gap()?;
        Ok(!self.punct(b'}'))
    }

    /// Finish a member. Returns whether another one follows.
    #[inline]
    pub fn next_member(&mut self) -> Result<bool, Fault> {
        self.gap()?;
        if self.punct(b',') {
            self.gap()?;
            Ok(!self.punct(b'}'))
        } else if self.punct(b'}') {
            Ok(false)
        } else {
            Err(self.fault("expected `,` or `}`"))
        }
    }

    /// Consume `key =` if the next member is spelled exactly like that.
    /// Anything else, including a quoted key, is left for `name`.
    ///
    /// Inline tables are read like in the `toml` crate, which also accepts
    /// newlines and comments around the equals sign.
    #[inline]
    pub fn at_key(&mut self, key: &str) -> bool {
        let Some(rest) = self.rest.strip_prefix(key) else {
            return false;
        };
        let mut c = Self { rest, ..*self };
        if c.eat(" = ").is_none() && (c.gap().is_err() || !c.punct(b'=')) {
            return false;
        }
        if c.gap().is_err() {
            return false;
        }
        *self = c;
        true
    }

    /// One segment of a key and the blanks after it.
    pub fn name(&mut self) -> Result<Cow<'a, str>, Fault> {
        let start = *self;
        let key = if let Some(quote @ (b'"' | b'\'')) = self.peek() {
            // `""` is a valid key, but `"""` opens a multiline string.
            if self.rest.as_bytes().starts_with(&[quote; 3]) {
                return Err(self.fault("a key cannot be a multiline string"));
            }
            self.value()
        } else {
            let bare = |b: &&u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
            let n = self.rest.as_bytes().iter().take_while(bare).count();
            let (key, rest) = self.rest.split_at(n);
            self.rest = rest;
            (n != 0).then_some(Cow::Borrowed(key))
        };
        self.horizontal();
        key.ok_or_else(|| start.fault("expected a key"))
    }

    fn equals(&mut self) -> Result<(), Fault> {
        self.gap()?;
        if !self.punct(b'=') {
            return Err(self.fault("expected `=` after a key"));
        }
        self.gap()
    }

    /// The value of a field whose `key =` was consumed.
    #[inline]
    pub fn field<T: Field<'a>>(&mut self, name: &str) -> Result<T, Fault> {
        T::take(self).map_err(|fault| in_field(fault, name))
    }

    /// The remainder of a field found by `name`.
    pub fn fill<T: Field<'a>>(&mut self, slot: &mut Option<T>, name: &str) -> Result<(), Fault> {
        if slot.is_some() {
            return Err(self.fault(format!("duplicate key `{name}`")));
        }
        if self.peek() == Some(b'.') {
            return Err(self.fault(format!(
                "field `{name}` needs one value, but the key continues with a dot"
            )));
        }
        self.equals()?;
        *slot = Some(self.field(name)?);
        Ok(())
    }

    #[inline]
    pub fn required<T>(&self, slot: Option<T>, name: &str) -> Result<T, Fault> {
        slot.ok_or_else(|| self.fault(format!("missing field `{name}`")))
    }

    /// Check and discard any value. Returns what it was.
    pub(crate) fn skip_value(&mut self) -> Result<&'static str, Fault> {
        let start = *self;
        match self.peek() {
            Some(b'"' | b'\'') => {
                let (_, end) = crate::quoted::decode(self.rest).ok_or_else(|| {
                    self.fault("unclosed string, invalid escape or control character")
                })?;
                self.rest = &self.rest[end..];
                Ok("a string")
            }
            Some(b'[') => self.nested(|c| {
                c.items(|c| c.skip_value().map(drop))?;
                Ok("an array")
            }),
            Some(b'{') => self.nested(|c| {
                let mut keys = Keys::default();
                let mut more = c.open()?;
                while more {
                    let key = c.name()?;
                    keys.member(c, key)?;
                    more = c.next_member()?;
                }
                Ok("a table")
            }),
            None | Some(b',' | b']' | b'}' | b'\n' | b'\r' | b'#') => {
                Err(self.fault("expected a value"))
            }
            _ => {
                if self.quick::<bool>().is_some() {
                    return Ok("a boolean");
                }
                if self.quick::<f64>().is_some() {
                    let raw = &start.rest[..start.remaining() - self.remaining()];
                    let float = !raw.starts_with("0x") && raw.contains(['.', 'e', 'E', 'i', 'n']);
                    return Ok(if float { "a float" } else { "an integer" });
                }
                if self.quick::<Datetime>().is_some() {
                    return Ok("a date-time");
                }
                Err(self.fault("invalid value"))
            }
        }
    }

    /// The default for `Field::take`.
    #[inline]
    pub(crate) fn exact<T: Field<'a>>(&mut self, expected: &str) -> Result<T, Fault> {
        self.quick().ok_or_else(|| self.mismatch(expected))
    }
}

#[cold]
fn in_field(fault: Fault, name: &str) -> Fault {
    let (remaining, message) = *fault.0;
    Fault(Box::new((
        remaining,
        format!("{message} in `{name}`").into(),
    )))
}

/// Defined keys. `None` holds a value, `Some` was created by a dotted key
/// and can be extended by another one.
#[derive(Default)]
struct Keys<'a>(BTreeMap<Cow<'a, str>, Option<Keys<'a>>>);

impl<'a> Keys<'a> {
    fn member(&mut self, c: &mut Cursor<'a>, mut key: Cow<'a, str>) -> Result<(), Fault> {
        let duplicate = |c: &Cursor<'_>| c.fault("duplicate key");
        let mut table = self;
        let mut depth = c.depth;
        while c.punct(b'.') {
            if depth == MAX_DEPTH {
                return Err(c.fault("dotted key is nested too deeply"));
            }
            depth += 1;
            c.horizontal();
            table = table
                .0
                .entry(key)
                .or_insert_with(|| Some(Keys::default()))
                .as_mut()
                .ok_or_else(|| duplicate(c))?;
            key = c.name()?;
        }
        if table.0.insert(key, None).is_some() {
            return Err(duplicate(c));
        }
        c.equals()?;
        c.skip_value().map(drop)
    }
}

/// Members that the row type does not name.
#[derive(Default)]
pub struct Unknown<'a>(Keys<'a>);

impl<'a> Unknown<'a> {
    /// They are ignored like in Serde, but have to be valid TOML.
    pub fn skip(&mut self, c: &mut Cursor<'a>, key: Cow<'a, str>) -> Result<(), Fault> {
        self.0.member(c, key)
    }

    /// An ordinary row has already consumed the key and equals sign.
    pub fn skip_assignment(&mut self, c: &mut Cursor<'a>, key: Cow<'a, str>) -> Option<()> {
        if self.0.0.insert(key, None).is_some() {
            return None;
        }
        c.skip_value().ok().map(drop)
    }

    /// For `deny_unknown_fields`.
    #[cold]
    pub fn deny(&self, c: &Cursor<'a>, key: Cow<'a, str>) -> Result<(), Fault> {
        Err(c.fault(format!("unknown field `{}`", key.escape_debug())))
    }
}

pub(crate) fn take_borrowed<'a>(c: &mut Cursor<'a>) -> Result<&'a str, Fault> {
    c.quick()
        .ok_or_else(|| match crate::quoted::decode(c.rest) {
            Some((Cow::Owned(_), _)) => {
                c.fault("this string has escapes and cannot be borrowed, use Cow<str> or String")
            }
            _ => c.mismatch("a string"),
        })
}

pub(crate) fn take_vec<'a, T: Field<'a>>(c: &mut Cursor<'a>) -> Result<Vec<T>, Fault> {
    let mut values = Vec::new();
    c.items(|c| {
        values.push(T::take(c)?);
        Ok(())
    })?;
    Ok(values)
}

pub(crate) fn take_array<'a, T: Field<'a>, const N: usize>(
    c: &mut Cursor<'a>,
) -> Result<[T; N], Fault> {
    let start = *c;
    let wrong_length = || start.fault(format!("expected an array of {N} elements"));
    let mut values = [const { None }; N];
    let mut n = 0;
    c.items(|c| {
        *values.get_mut(n).ok_or_else(wrong_length)? = Some(T::take(c)?);
        n += 1;
        Ok(())
    })?;
    if n != N {
        return Err(wrong_length());
    }
    Ok(values.map(Option::unwrap))
}

impl<'a> Field<'a> for Time {
    const EXPECTED: &'static str = "a local time";
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        match c.value::<Datetime>()? {
            Datetime {
                date: None,
                time,
                offset: None,
            } => time,
            _ => None,
        }
    }
}

/// A nested row type. It keeps the unusual spellings of its own fields.
pub fn take_table<'a, T: crate::TomlRow<'a>>(c: &mut Cursor<'a>) -> Result<T, Fault> {
    c.nested(T::read_inline)
}

/// Whether text after the rows is only blanks and comments.
pub(crate) fn only_trivia(text: &str) -> bool {
    let mut c = Cursor::new(text);
    c.trivia().is_some() && c.done()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TomlRow;
    use serde::{Deserialize, de::IgnoredAny};
    use toml::de::ValueDeserializer;

    fn skip(text: &str) -> bool {
        let mut c = Cursor::new(text);
        c.skip_value().is_ok() && c.done()
    }

    // Members that no field names still have to be valid.
    #[test]
    fn skipped_values_follow_the_reference_grammar() {
        const PARTS: [&str; 40] = [
            "{",
            "}",
            "[",
            "]",
            ",",
            "=",
            ".",
            "a",
            "b",
            "'a'",
            "\"b\"",
            "''",
            "\"\\u0061\"",
            "1",
            "0",
            "-0",
            "1_0",
            "0x1f",
            "0b2",
            "1.5",
            "1e3",
            "inf",
            "nan",
            "true",
            "false",
            "1979-05-27",
            "07:32:00",
            "1979-05-27 07:32:00Z",
            "\n",
            " ",
            "# c\n",
            "'''\n'\n'''",
            "a = 1",
            "a.b = 1",
            "a.c = 2",
            "b = []",
            "{ a = 1 }",
            "[ 1, ]",
            "\r",
            "+",
        ];
        let mut seed = 3u64;
        let mut valid = 0;
        for i in 0..400_000 {
            let mut text = ["{ ", "[", ""][i % 3].to_owned();
            for _ in 0..1 + i % 6 {
                seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                text += PARTS[(seed >> 33) as usize % PARTS.len()];
                if seed >> 60 < 9 {
                    text += [", ", ","][(seed >> 59) as usize % 2];
                }
            }
            text += ["}", "]", ""][i % 3];
            let want = ValueDeserializer::parse(&text).and_then(IgnoredAny::deserialize);
            let want = want.is_ok();
            // `parse` also takes blanks around a value.
            if text.trim_matches([' ', '\n', '\r']) != text || text.contains("# c\n") && i % 3 == 2
            {
                continue;
            }
            assert_eq!(skip(&text), want, "{text:?}");
            valid += usize::from(want);
        }
        assert!(valid > 10_000, "{valid}");
    }

    #[derive(Debug, PartialEq, Deserialize, TomlRow)]
    struct Tree {
        #[serde(default)]
        next: Vec<Tree>,
    }

    #[derive(Debug, PartialEq, Deserialize, TomlRow)]
    #[serde(deny_unknown_fields)]
    struct Strict<'a> {
        a: &'a str,
        b: Option<[u8; 2]>,
        time: Option<Time>,
    }

    #[test]
    fn nested_types_cannot_exhaust_the_stack() {
        for (depth, valid) in [(10, true), (79, true), (100, false), (100_000, false)] {
            for open in ["{ next = [", "{ other = ["] {
                let close = "] }".repeat(depth);
                let text = format!("{}{close}", open.repeat(depth));
                let tree = Tree::take(&mut Cursor::new(&text));
                // Unknown members nest twice per level.
                let limit = if open.contains("next") {
                    depth
                } else {
                    2 * depth
                };
                assert_eq!(tree.is_ok(), valid && limit < 80, "{depth} {open}");
            }
        }
    }

    #[test]
    fn strict_rows_in_any_order() {
        let read = |text| Strict::take(&mut Cursor::new(text));
        let row = |b, time| Strict { a: "x", b, time };
        let noon = Time {
            hour: 12,
            minute: 0,
            second: Some(0),
            nanosecond: None,
        };
        assert_eq!(read("{a='x'}").unwrap(), row(None, None));
        for text in [
            "{ a = 'x', b = [1, 2,], time = 12:00:00 }",
            "{\n\t'time' = 12:00:00, # c\n b=[ # c\n1\n,2], \"\\u0061\" = 'x', }",
        ] {
            assert_eq!(read(text).unwrap(), row(Some([1, 2]), Some(noon)));
        }
        for text in [
            "{ a = 'x', c = 1 }",
            "{ a = \"\\u0061\" }",
            "{ a = 'x', b = [1] }",
            "{ a = 'x', b = [1, 2, 3] }",
            "{ a = 'x', b = [1, 256] }",
            "{ a = 'x', time = 1979-05-27 }",
            "{ a = 'x', a = 'x' }",
            "{ 'a' = 'x', a = 'x' }",
            "{ '''a''' = 'x' }",
            "{ ab = 'x' }",
            "{ a = truest }",
        ] {
            assert!(read(text).is_err(), "{text}");
        }
    }
}
