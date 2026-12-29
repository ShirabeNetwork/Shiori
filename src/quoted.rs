//! String boundaries and escape decoding share the same local bitmaps.
//! Each task starts at a record boundary, so no escape state is shared.
use std::borrow::Cow;

const LANES: usize = 16;

/// Exact byte matches in little-endian order. Isolating bit 7 prevents a
/// carry from a matching byte from changing the next lane's result.
#[inline]
fn matches8(word: u64, byte: u8) -> u16 {
    const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let x = word ^ (u64::from(byte) * 0x0101_0101_0101_0101);
    let marks = !(((x & LOW) + LOW) | x) & !LOW;
    ((marks >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) as u16
}

/// A set bit marks a backslash that introduces an escape. Ignore byte zero
/// if the preceding word already escaped it. Adding the odd run starts
/// propagates a carry through exactly those runs, toggling the parity of
/// the introducers there. The last introducer escapes the next word's head.
#[inline]
fn introducers(slashes: u16, carry: u16) -> u16 {
    const EVEN: u16 = 0x5555;
    let runs = slashes & !carry;
    let odd_starts = runs & !(runs << 1) & !EVEN;
    let odd_runs = runs ^ runs.wrapping_add(odd_starts);
    runs & (EVEN ^ odd_runs)
}

/// Start and end of the closing delimiter, relative to the string body.
/// Like cuJSON's escaped-quote mask, each word needs one bit of incoming
/// state. Only real escape positions reach the value decoder. The boundary
/// scanner supplies an empty visitor and does no decoding.
#[inline]
fn walk(
    body: &[u8],
    quote: u8,
    multi: bool,
    mut escape: impl FnMut(usize) -> Option<()>,
) -> Option<(usize, usize)> {
    let mut carry = 0;
    for (word, piece) in body.chunks(LANES).enumerate() {
        let start = word * LANES;
        let mut tail = [0; LANES];
        let bytes = piece.first_chunk::<LANES>().unwrap_or_else(|| {
            tail[..piece.len()].copy_from_slice(piece);
            &tail
        });
        let lo = u64::from_le_bytes(*bytes.first_chunk().unwrap());
        let hi = u64::from_le_bytes(*bytes.last_chunk().unwrap());
        let mask = |b| matches8(lo, b) | (matches8(hi, b) << 8);
        let mut active = if quote == b'"' {
            introducers(mask(b'\\'), carry)
        } else {
            0
        };
        let mut quotes = mask(quote) & !((active << 1) | carry);
        carry = active >> (LANES - 1);

        // A delimiter can straddle two words. Once the first quote is
        // unescaped, the next quotes in a run cannot be escaped.
        let mut close = None;
        if multi {
            while quotes != 0 {
                let at = start + quotes.trailing_zeros() as usize;
                if body[at..].starts_with(&[quote; 3]) {
                    let extra = body[at + 3..]
                        .iter()
                        .take(2)
                        .take_while(|&&b| b == quote)
                        .count();
                    close = Some((at + extra, at + extra + 3));
                    break;
                }
                quotes &= quotes - 1;
            }
        } else {
            if mask(b'\n').trailing_zeros() < quotes.trailing_zeros() {
                return None;
            }
            if quotes != 0 {
                let at = start + quotes.trailing_zeros() as usize;
                close = Some((at, at + 1));
            }
        }
        // Exclude backslashes belonging to the next value or a comment.
        if quotes != 0 {
            active &= (quotes & quotes.wrapping_neg()) - 1;
        }
        while active != 0 {
            escape(start + active.trailing_zeros() as usize)?;
            active &= active - 1;
        }
        if close.is_some() {
            return close;
        }
    }
    None
}

/// Skip a string while proving record boundaries, even in a partial window.
/// A raw newline ends a broken single-line string for error recovery.
pub(crate) fn skip(text: &[u8]) -> usize {
    let quote = text[0];
    let multi = text.starts_with(&[quote; 3]);
    let opening = if multi { 3 } else { 1 };
    let body = &text[opening..];
    match walk(body, quote, multi, |_| Some(())) {
        Some((_, end)) => opening + end,
        None if multi => text.len(),
        None => memchr::memchr(b'\n', text).unwrap_or(text.len()),
    }
}

fn newline(s: &str) -> Option<&str> {
    s.strip_prefix('\n').or_else(|| s.strip_prefix("\r\n"))
}

/// Consume a line-ending backslash, including blank lines and indentation.
fn continuation(s: &str) -> Option<&str> {
    let mut rest = newline(s.trim_start_matches([' ', '\t']))?;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        match newline(rest) {
            Some(more) => rest = more,
            None => return Some(rest),
        }
    }
}

#[inline]
fn unescape(s: &str) -> Option<(char, usize)> {
    let id = *s.as_bytes().first()?;
    let ch = match id {
        b'b' => '\x08',
        b't' => '\t',
        b'n' => '\n',
        b'f' => '\x0c',
        b'r' => '\r',
        b'e' => '\x1b',
        b'"' => '"',
        b'\\' => '\\',
        b'x' | b'u' | b'U' => {
            let width = match id {
                b'x' => 2,
                b'u' => 4,
                _ => 8,
            };
            let mut value = 0u32;
            for &byte in s.as_bytes().get(1..=width)? {
                let digit = match byte {
                    b'0'..=b'9' => byte - b'0',
                    b'a'..=b'f' | b'A'..=b'F' => (byte | 32) - b'a' + 10,
                    _ => return None,
                };
                value = (value << 4) | u32::from(digit);
            }
            return Some((char::from_u32(value)?, width + 1));
        }
        _ => return None,
    };
    Some((ch, 1))
}

#[inline]
fn valid(text: &str, multi: bool) -> bool {
    if !multi {
        return crate::row::clean(text.as_bytes());
    }
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(i, &b)| match b {
        b'\r' => bytes.get(i + 1) == Some(&b'\n'),
        b'\t' | b'\n' => true,
        _ => b >= 32 && b != 127,
    })
}

/// Handle all four TOML delimiters. Borrow the body until an escape
/// requires new storage. Literal strings never process backslashes.
pub(crate) fn decode(text: &str) -> Option<(Cow<'_, str>, usize)> {
    let quote = *text.as_bytes().first()?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let multi = text.as_bytes().starts_with(&[quote; 3]);
    let body = if multi {
        let content = &text[3..];
        newline(content).unwrap_or(content)
    } else {
        &text[1..]
    };
    let mut out = String::new();
    let mut from = 0;
    let (end, next) = walk(body.as_bytes(), quote, multi, |at| {
        let part = body.get(from..at)?;
        if !valid(part, multi) {
            return None;
        }
        if out.capacity() == 0 {
            out.reserve((at + 32).min(body.len()));
        }
        out.push_str(part);
        let rest = &body[at + 1..];
        if multi && rest.starts_with([' ', '\t', '\n', '\r']) {
            from = body.len() - continuation(rest)?.len();
        } else {
            let (ch, consumed) = unescape(rest)?;
            out.push(ch);
            from = at + 1 + consumed;
        }
        Some(())
    })?;
    let tail = body.get(from..end)?;
    if !valid(tail, multi) {
        return None;
    }
    // The reference deserializer borrows after leading continuations, but
    // emits multiple segments for embedded CRLF in a basic string. Match
    // its borrowing contract even though the bytes could be viewed as one.
    let value = if out.is_empty() && !(multi && quote == b'"' && tail.contains('\r')) {
        Cow::Borrowed(tail)
    } else {
        out.push_str(tail);
        Cow::Owned(out)
    };
    Some((value, text.len() - body.len() + next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_slash_mask_with_and_without_a_carry() {
        for mask in 0..=u16::MAX {
            let bytes: [u8; LANES] =
                std::array::from_fn(|i| if mask & (1 << i) != 0 { b'\\' } else { b'"' });
            for byte in [b'\\', b'"'] {
                let lo = u64::from_le_bytes(*bytes.first_chunk().unwrap());
                let hi = u64::from_le_bytes(*bytes.last_chunk().unwrap());
                let bits = matches8(lo, byte) | (matches8(hi, byte) << 8);
                assert_eq!(bits, if byte == b'\\' { mask } else { !mask });
            }
            for carry in [0, 1] {
                let mut escaped = carry != 0;
                let mut expected = 0;
                for (i, &byte) in bytes.iter().enumerate() {
                    escaped = !escaped && byte == b'\\';
                    expected |= u16::from(escaped) << i;
                }
                assert_eq!(introducers(mask, carry), expected);
            }
        }
    }

    #[test]
    fn word_matches_do_not_leak_into_adjacent_lanes() {
        for byte in [b'\\', b'"', b'\'', b'\n'] {
            for i in 0..8 {
                for other in 0..=u8::MAX {
                    let mut word = [byte; 8];
                    word[i] = other;
                    let want = if byte == other { 255 } else { 255 ^ (1 << i) };
                    assert_eq!(matches8(u64::from_le_bytes(word), byte), want);
                }
            }
        }
    }
}
