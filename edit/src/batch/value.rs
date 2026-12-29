use crate::{invalid, quote};
use std::io;
pub use toml_datetime::{Date, Datetime};

/// A type-directed TOML literal for [super::Key::value]. Only the built-in
/// encoders can be used here. Use Editor::replace for raw text patches.
pub trait BatchValue: private::Sealed {
    type Input<'a>;
    #[doc(hidden)]
    fn encode(input: Self::Input<'_>) -> io::Result<Literal>;
}

mod private {
    pub trait Sealed {}
}

// Keep types until after resolution. In particular, a date and a string
// containing that date must never compare equal.
#[doc(hidden)]
pub enum Literal {
    Temporal(Datetime),
    Text(String),
    Integer(i128),
    Float(f64),
    Boolean(bool),
}

impl Literal {
    pub(super) fn render(self, old: Option<&str>) -> Option<String> {
        let text = match self {
            Self::Text(s) => {
                if let Some(old) = old {
                    let source = toml_parser::Source::new(old);
                    if let Some(t) = source.lex().next()
                        && t.kind().encoding().is_some()
                        && t.span().end() == old.len()
                        && let Some(raw) = source.get(t)
                    {
                        let mut decoded = String::new();
                        let mut err = None;
                        let _ = raw.decode_scalar(&mut decoded, &mut err);
                        if err.is_none() && decoded == s {
                            return None;
                        }
                        if old.starts_with('\'')
                            && !s.contains('\'')
                            && s.bytes().all(|b| b == b'\t' || (b >= 32 && b != 127))
                        {
                            return Some(format!("'{s}'"));
                        }
                    }
                }
                quote(&s)
            }
            Self::Integer(n) => {
                if old.and_then(integer) == Some(n) {
                    return None;
                }
                n.to_string()
            }
            Self::Float(n) => {
                if let Some(old) = old
                    && old.contains(['.', 'e', 'E'])
                    && !old.starts_with("0x")
                    && old
                        .replace('_', "")
                        .parse::<f64>()
                        .is_ok_and(|v| v.to_bits() == n.to_bits())
                {
                    return None;
                }
                if n.is_nan() {
                    "nan".to_owned()
                } else {
                    format!("{n:?}")
                }
            }
            Self::Temporal(time) => {
                if old.and_then(|s| s.parse::<Datetime>().ok()) == Some(time) {
                    return None;
                }
                let mut text = time.to_string();
                if old.is_some_and(|s| s.as_bytes().get(10) == Some(&b' '))
                    && text.as_bytes().get(10) == Some(&b'T')
                {
                    text.replace_range(10..11, " ");
                }
                text
            }
            Self::Boolean(b) => b.to_string(),
        };
        (old != Some(text.as_str())).then_some(text)
    }
}

fn integer(old: &str) -> Option<i128> {
    let digits = old.replace('_', "");
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(raw) = digits.strip_prefix(prefix) {
            return i128::from_str_radix(raw, radix).ok();
        }
    }
    digits.parse().ok()
}

impl private::Sealed for Date {}
impl BatchValue for Date {
    type Input<'a> = &'a str;
    fn encode(input: &str) -> io::Result<Literal> {
        let mut parts = input.split('-');
        let mut digits = |min, max| -> io::Result<&str> {
            parts
                .next()
                .filter(|s| (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| invalid("expected a date such as 1970-01-01"))
        };
        let year = digits(4, 4)?;
        let month = digits(1, 2)?;
        let day = digits(1, 2)?;
        if parts.next().is_some() {
            return Err(invalid("unexpected date suffix"));
        }
        format!("{year}-{month:0>2}-{day:0>2}")
            .parse::<Datetime>()
            .map(Literal::Temporal)
            .map_err(|_| invalid("invalid calendar date"))
    }
}

impl private::Sealed for Datetime {}
impl BatchValue for Datetime {
    type Input<'a> = &'a str;
    fn encode(input: &str) -> io::Result<Literal> {
        input
            .parse::<Datetime>()
            .map(Literal::Temporal)
            .map_err(|_| invalid("invalid TOML date or time"))
    }
}

impl private::Sealed for String {}
impl BatchValue for String {
    type Input<'a> = &'a str;
    fn encode(input: &str) -> io::Result<Literal> {
        Ok(Literal::Text(input.to_owned()))
    }
}

macro_rules! scalars {
    ($variant:ident: $($t:ty),*) => { $(
        impl private::Sealed for $t {}
        impl BatchValue for $t {
            type Input<'a> = Self;
            fn encode(input: Self) -> io::Result<Literal> { Ok(Literal::$variant(input.into())) }
        }
    )* };
}
scalars!(Integer: i8, i16, i32, i64, u8, u16, u32, u64);
scalars!(Boolean: bool);
scalars!(Float: f64);
