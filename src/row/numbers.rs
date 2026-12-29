//! Numeric fields. Short decimals stay in the generated decoder's loop.
//! Other spellings are checked one token at a time without parsing a row twice.
use super::{Cursor, Field};

fn integer(raw: &str) -> Option<i128> {
    let (radix, digits, negative) = match raw.as_bytes() {
        [b'0', b'x', ..] => (16, &raw[2..], false),
        [b'0', b'o', ..] => (8, &raw[2..], false),
        [b'0', b'b', ..] => (2, &raw[2..], false),
        _ => {
            let digits = raw.strip_prefix(['-', '+']).unwrap_or(raw);
            if digits.len() > 1 && digits.starts_with('0') {
                return None;
            }
            (10, digits, raw.starts_with('-'))
        }
    };
    let mut value = 0u64;
    let mut after_digit = false;
    for b in digits.bytes() {
        if b == b'_' && after_digit {
            after_digit = false;
            continue;
        }
        let digit = char::from(b).to_digit(radix)?;
        value = value
            .checked_mul(u64::from(radix))?
            .checked_add(u64::from(digit))?;
        after_digit = true;
    }
    if !after_digit {
        return None;
    }
    if negative {
        i64::try_from(-i128::from(value)).ok().map(i128::from)
    } else {
        Some(i128::from(value))
    }
}

macro_rules! integers {
    ($($t:ty),*) => { $(impl<'a> Field<'a> for $t {
        const EXPECTED: &'static str = concat!("an integer in the range of ", stringify!($t));
        #[inline]
        fn read(c: &mut Cursor<'a>) -> Option<Self> {
            let start = *c;
            let negative = c.negative();
            let (value, n) = c.whole()?;
            if n < 18 && !matches!(c.rest.as_bytes().first(), Some(b'_' | b'x' | b'o' | b'b')) {
                return Self::try_from(if negative { -value } else { value }).ok();
            }
            *c = start;
            Self::try_from(integer(c.scalar())?).ok()
        }
    })* };
}
integers!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

fn float(raw: &str) -> Option<f64> {
    let digits = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    if matches!(digits, "nan" | "inf") {
        return raw.parse().ok();
    }
    if raw.starts_with("0x") || !raw.contains(['.', 'e', 'E']) {
        return Some(integer(raw)? as f64);
    }
    // A separator is legal only between two digits of the same component.
    // Validate before erasing it, including in the exponent.
    let normalized;
    let raw = if raw.contains('_') {
        for (i, _) in raw.match_indices('_') {
            let b = raw.as_bytes();
            if i == 0 || !b[i - 1].is_ascii_digit() || !b.get(i + 1)?.is_ascii_digit() {
                return None;
            }
        }
        normalized = raw.replace('_', "");
        normalized.as_str()
    } else {
        raw
    };
    let number = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    let mantissa = number.split(['e', 'E']).next()?;
    let (whole, part) = mantissa.split_once('.').unwrap_or((mantissa, "0"));
    if whole.is_empty()
        || (whole.len() > 1 && whole.starts_with('0'))
        || part.is_empty()
        || !whole
            .bytes()
            .chain(part.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    // Rust validates the rest of the exponent and performs the rounding.
    raw.parse::<f64>().ok().filter(|v| v.is_finite())
}

impl<'a> Field<'a> for f64 {
    const EXPECTED: &'static str = "a number";
    #[inline]
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let start = *c;
        let negative = c.negative();
        if let Some((whole, n)) = c.whole()
            && c.eat(".").is_some()
        {
            let (part, digits) = c.digits();
            if n + digits <= 15 && digits != 0 && !c.rest.starts_with(['e', 'E', '_']) {
                // Both operands are exact, so one division rounds correctly.
                const POWERS: [f64; 16] = [
                    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14,
                    1e15,
                ];
                let value = (whole * 10i64.pow(digits as u32) + part) as f64 / POWERS[digits];
                return Some(if negative { -value } else { value });
            }
        }
        *c = start;
        float(c.scalar())
    }
}

impl<'a> Field<'a> for f32 {
    const EXPECTED: &'static str = "a number";
    fn read(c: &mut Cursor<'a>) -> Option<Self> {
        let raw = c.scalar();
        // Serde casts integer tokens straight to f32, avoiding double rounding.
        if raw.starts_with("0x") || !raw.contains(['.', 'e', 'E', 'i', 'n']) {
            return Some(integer(raw)? as f32);
        }
        Some(float(raw)? as f32)
    }
}
