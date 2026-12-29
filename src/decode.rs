use crate::{
    Chunks, Error, Input, Parser, Path, Stats, Table, TomlDecode, Value,
    row::Cursor,
    rows::scan::Layout,
    split::{self, Walk},
};
use memchr::memmem;
use rayon::prelude::*;
use serde::Deserialize;
use std::{borrow::Cow, collections::BTreeMap};
use toml::{
    Spanned,
    de::{DeArray, DeTable, DeValue, ValueDeserializer},
};

pub(crate) fn bare(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// Only the metadata is deserialized here. An empty placeholder lets Serde
// check required fields without having to default the large field.
fn prefix<'a, D: Deserialize<'a>>(text: &'a str, name: &'a str, empty: DeValue<'a>) -> Option<D> {
    let mut doc = DeTable::parse(text).ok()?;
    let span = text.len()..text.len();
    let key = Spanned::new(span.clone(), Cow::Borrowed(name));
    if doc
        .get_mut()
        .insert(key, Spanned::new(span, empty))
        .is_some()
    {
        // Includes dotted and quoted definitions. This must not overwrite
        // a static array, an earlier AoT, an inline table or a dotted key.
        return None;
    }
    D::deserialize(toml::Deserializer::from(doc)).ok()
}

// Limit unsuccessful probes for an absent field. The common case matches
// in the first few lines. The prefix itself must form a complete document.
fn start(bytes: &[u8], marker: &[u8]) -> Option<usize> {
    let bom = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let probe = &bytes[..bytes.len().min(1024 * 1024)];
    let mut pos = bom;
    while pos < probe.len() {
        if probe[pos..].starts_with(&marker[1..]) {
            return Some(pos);
        }
        pos = crate::inline::skip_line(probe, pos);
    }
    None
}

/// `Error` has no public way to set a span. A deserializer adds the span of
/// its value to an error without one, so let it reject a constructed value.
pub(crate) fn spanned(at: usize, message: impl std::fmt::Display) -> Error {
    struct Reject<'m>(&'m dyn std::fmt::Display);
    impl<'de> serde::de::Visitor<'de> for Reject<'_> {
        type Value = Error;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(f)
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Error, E> {
            Err(E::custom(self.0))
        }
    }
    let value = toml::Spanned::new(at..at, DeValue::Boolean(false));
    match serde::Deserializer::deserialize_any(ValueDeserializer::from(value), Reject(&message)) {
        Ok(error) | Err(error) => error,
    }
}

fn direct_rows<'a, T>(
    s: &'a str,
    base: usize,
    header: &str,
    read: &impl Fn(&mut Cursor<'a>) -> Option<T>,
) -> Result<Vec<T>, Error> {
    let mut c = Cursor::new(s);
    let at = |c: &Cursor<'_>| base + s.len() - c.remaining();
    let mut rows = Vec::with_capacity((s.len() / 128).min(8192));
    while !c.done() {
        c.row_header(header)
            .and_then(|_| c.line_end())
            .ok_or_else(|| spanned(at(&c), format!("expected {header}")))?;
        let row = read(&mut c)
            .ok_or_else(|| spanned(at(&c), "invalid or unsupported field in a direct row"))?;
        if c.end_of_row() != Some(true) {
            return Err(spanned(at(&c), "unexpected text after the row"));
        }
        rows.push(row);
    }
    Ok(rows)
}

// Rebase Serde's Spanned<T> values and keys into the original blob before
// passing the fragment to a user-provided Deserialize implementation.
pub(crate) fn absolute<'a>(item: Spanned<DeValue<'a>>, base: usize) -> Spanned<DeValue<'a>> {
    let span = item.span();
    let value = match item.into_inner() {
        DeValue::Array(a) => DeValue::Array(a.into_iter().map(|v| absolute(v, base)).collect()),
        DeValue::Table(t) => {
            let mut out = DeTable::new();
            for (key, value) in t {
                let k = key.span();
                out.insert(
                    Spanned::new(base + k.start..base + k.end, key.into_inner()),
                    absolute(value, base),
                );
            }
            DeValue::Table(out)
        }
        scalar => scalar,
    };
    Spanned::new(base + span.start..base + span.end, value)
}

fn one_key<'a, T: Deserialize<'a>>(s: &'a str, name: &str, base: usize) -> Option<T> {
    let table = DeTable::parse(s).ok()?.into_inner();
    if table.len() != 1 {
        return None;
    }
    let (key, value) = table.into_iter().next()?;
    if key.get_ref() != name {
        return None;
    }
    let value = if base == 0 {
        value
    } else {
        absolute(value, base)
    };
    T::deserialize(ValueDeserializer::from(value)).ok()
}

/// Use the same proven record boundaries as the callback API, including
/// when multiline strings contain header text. A secondary root anywhere
/// in a shard invalidates this plan.
pub fn rows<'a, D: Deserialize<'a>, T: crate::TomlRow<'a>>(
    input: Input<'a>,
    parser: Parser,
    name: &'a str,
) -> Result<(D, Chunks<T>, Stats), Error> {
    if !T::DIRECT {
        return serde_rows(input, parser, name);
    }
    decode_rows(input, parser, name, Path::Direct, |s, base, header| {
        direct_rows(s, base, header, &T::read)
    })
}

/// Explicit full grammar for each block. Generated rows never call this
/// after a failed direct read. Spans are relative to the original document.
pub fn serde_rows<'a, D: Deserialize<'a>, T: Deserialize<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'a str,
) -> Result<(D, Chunks<T>, Stats), Error> {
    decode_rows(input, parser, name, Path::BlockParser, |s, base, _| {
        one_key(s, name, base).ok_or_else(|| spanned(base, "invalid Serde row block"))
    })
}

fn decode_rows<'a, D: Deserialize<'a>, T: Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'a str,
    path: Path,
    decode: impl Fn(&'a str, usize, &str) -> Result<Vec<T>, Error> + Sync,
) -> Result<(D, Chunks<T>, Stats), Error> {
    let layout = Layout::new(name).map_err(|e| spanned(0, e))?;
    let header = layout.header();
    let bytes = input.bytes();
    let probe = &bytes[..bytes.len().min(1024 * 1024)];
    let bom = if probe.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let Walk::Boundary(at) = layout.follow(probe, bom, bom) else {
        return Err(spanned(
            0,
            format!("expected {header} at a line start in the first MiB"),
        ));
    };
    let prefix_text = input
        .text(0..at)
        .ok_or_else(|| spanned(0, "invalid UTF-8 in metadata"))?;
    let doc = prefix(prefix_text, name, DeValue::Array(DeArray::new()))
        .ok_or_else(|| spanned(0, "invalid metadata or conflicting array definition"))?;
    let cuts = layout.cuts(bytes, at, true, parser.block_bytes);
    let blocks = cuts.decode(input, |s, base| decode(s, base, header))?;
    let stats = Stats {
        blocks: blocks.len(),
        general_blocks: if path == Path::Direct {
            0
        } else {
            blocks.len()
        },
        path,
    };
    Ok((doc, Chunks(blocks), stats))
}

/// Explicit map plan. A shared subtree requires document-wide TOML semantics
/// and must be requested separately by the caller.
pub fn tables<'a, D: Deserialize<'a>, T: Deserialize<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'static str,
    set: impl FnOnce(&mut D, BTreeMap<String, T>),
) -> Result<(D, Stats), Error> {
    if !bare(name) {
        return Err(spanned(0, "the table name must be a bare key"));
    }
    let marker = format!("\n[{name}.");
    let bytes = input.bytes();
    let at = start(bytes, marker.as_bytes())
        .ok_or_else(|| spanned(0, format!("expected [{name}.child] in the first MiB")))?;
    let prefix_text = input
        .text(0..at)
        .ok_or_else(|| spanned(0, "invalid UTF-8 in metadata"))?;
    let mut doc = prefix(prefix_text, name, DeValue::Table(DeTable::new()))
        .ok_or_else(|| spanned(0, "invalid metadata or conflicting map definition"))?;
    let cuts = split::table_cuts(bytes, at, parser.block_bytes, marker.as_bytes());
    let parts = cuts.decode(input, |s, base| {
        // An explicit [name] parent in two blocks could otherwise be
        // redefined even though their child sets are disjoint.
        let mut pos = 0;
        while pos < s.len() {
            let line = s[pos..].trim_start_matches([' ', '\t']);
            if line.starts_with('[') && !line.starts_with(&marker[1..]) {
                return Err(spanned(
                    base + pos,
                    format!("expected an independent [{name}.child] table"),
                ));
            }
            pos = crate::inline::skip_line(s.as_bytes(), pos);
        }
        let part = one_key::<BTreeMap<String, T>>(s, name, base)
            .ok_or_else(|| spanned(base, "invalid table block"))?;
        Ok((base, part))
    })?;
    let stats = Stats {
        path: Path::Tables,
        blocks: parts.len(),
        general_blocks: parts.len(),
    };
    let mut map = BTreeMap::new();
    for (base, part) in parts {
        for (key, value) in part {
            if map.insert(key, value).is_some() {
                return Err(spanned(
                    base,
                    "a child table spans multiple blocks or was defined twice",
                ));
            }
        }
    }
    set(&mut doc, map);
    Ok((doc, stats))
}

// A dynamic tree or an explicit grammar plan can require document-wide
// semantics. No generated direct plan calls this function.
fn grammar<'de, D: Deserialize<'de>>(input: Input<'de>) -> Result<(D, Stats), Error> {
    let doc = match input {
        Input::Text(s) => toml::from_str(s),
        Input::Bytes(b) => toml::from_slice(b),
    }?;
    Ok((
        doc,
        Stats {
            path: Path::Reference,
            blocks: 1,
            general_blocks: 1,
        },
    ))
}

// A dynamic tree explicitly requests the full grammar. Decide the scope
// *before* parsing. Only a homogeneous array of tables can be split without
// a general-purpose merge. A conservative miss just chooses one block.
fn repeated_key(input: Input<'_>, parser: Parser) -> Option<&str> {
    let bytes = input.bytes();
    if bytes.len() < 2 * 256 * 1024 || bytes.len() / parser.block_bytes < 2 {
        return None;
    }
    let pos = start(bytes, b"\n[[")?;
    let from = pos + 2;
    let n = memmem::find(&bytes[from..bytes.len().min(from + 256)], b"]]")?;
    let key = input.text(from..from + n)?;
    let layout = Layout::new(key).ok()?;
    // Earlier tables might already define the same array with a quoted
    // spelling. Decide on a single scope before parsing any metadata.
    if memchr::memchr(b'[', &bytes[..pos]).is_some() || pos + layout.header().len() > 1024 * 1024 {
        return None;
    }
    let header = layout.header().as_bytes();
    let size = parser.block_bytes.max(64 * 1024);
    let homogeneous = bytes[pos..].par_chunks(size).enumerate().all(|(i, part)| {
        memchr::memchr_iter(b'\n', part).all(|n| {
            let line = &bytes[pos + i * size + n + 1..];
            let skip = line
                .iter()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            line.get(skip) != Some(&b'[') || line[skip..].starts_with(header)
        })
    });
    homogeneous.then_some(key)
}

fn dynamic_rows(input: Input<'_>, parser: Parser, key: &str) -> Result<(Table, Stats), Error> {
    // Dynamic values retain no spans, so don't rebase every key.
    let (mut root, records, stats) =
        decode_rows::<Table, Value>(input, parser, key, Path::BlockParser, |s, base, _| {
            one_key(s, key, 0).ok_or_else(|| spanned(base, "invalid table block"))
        })?;
    root.insert(key.to_owned(), Value::Array(records.into_vec()));
    Ok((root, stats))
}

impl<'de> TomlDecode<'de> for Table {
    fn try_decode(input: Input<'de>, parser: Parser) -> Result<(Self, Stats), Error> {
        match repeated_key(input, parser) {
            Some(key) => dynamic_rows(input, parser, key),
            None => grammar(input),
        }
    }
}

impl<'de> TomlDecode<'de> for Value {
    fn try_decode(input: Input<'de>, parser: Parser) -> Result<(Self, Stats), Error> {
        // A metadata prefix can include the Value visitor's private datetime key.
        match repeated_key(input, parser) {
            Some(key) if input.bytes().starts_with(b"[[") => {
                let (table, stats) = dynamic_rows(input, parser, key)?;
                Ok((Value::Table(table), stats))
            }
            _ => grammar(input),
        }
    }
}
