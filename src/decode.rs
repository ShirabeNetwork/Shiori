use crate::{
    Chunks, Input, Parser, Path, Stats, Table, TomlDecode, Value,
    row::{Cursor, Field},
    split,
};
use memchr::{memmem, memrchr};
use serde::Deserialize;
use std::{borrow::Cow, collections::BTreeMap};
use toml::{
    Spanned,
    de::{DeArray, DeTable, DeValue, ValueDeserializer},
};

fn bare(key: &str) -> bool {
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
    if bytes[bom..].starts_with(&marker[1..]) {
        return Some(bom);
    }
    memmem::find(&bytes[..bytes.len().min(1024 * 1024)], marker).map(|pos| pos + 1)
}

fn direct_rows<'a, T>(
    s: &'a str,
    header: &str,
    read: &impl Fn(&mut Cursor<'a>) -> Option<T>,
) -> Option<Vec<T>> {
    let mut c = Cursor::new(s);
    c.trivia()?;
    if c.done() {
        return Some(Vec::new());
    }
    let mut rows = Vec::with_capacity((s.len() / 128).min(8192));
    while !c.done() {
        c.eat(header)?;
        c.line_end()?;
        rows.push(read(&mut c)?);
        if !c.end_of_row()? {
            return None;
        }
    }
    Some(rows)
}

// Rebase Serde's Spanned<T> values and keys into the original blob before
// passing the fragment to a user-provided Deserialize implementation.
fn absolute<'a>(item: Spanned<DeValue<'a>>, base: usize) -> Spanned<DeValue<'a>> {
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

/// Complete shards begin with a new element of exactly one top-level AoT.
/// A cut inside a string/array leaves an incomplete *preceding* fragment.
/// Its parse must fail. No assumption about independently valid suffixes
/// is needed. A secondary root anywhere in a shard invalidates this plan.
pub fn rows<'a, D: Deserialize<'a>, T: Deserialize<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'a str,
    read: impl Fn(&mut Cursor<'a>) -> Option<T> + Sync,
) -> Option<(D, Chunks<T>, Stats)> {
    decode_rows::<D, T, true>(input, parser, name, read)
}

// A generic toml::Value retains no source spans. For that known output,
// avoid rebuilding the entire temporary syntax tree to rebase its spans.
// User Deserialize implementations must still see absolute file offsets.
fn decode_rows<'a, D: Deserialize<'a>, T: Deserialize<'a> + Send, const REBASE_SPANS: bool>(
    input: Input<'a>,
    parser: Parser,
    name: &'a str,
    read: impl Fn(&mut Cursor<'a>) -> Option<T> + Sync,
) -> Option<(D, Chunks<T>, Stats)> {
    if !bare(name) {
        return None;
    }
    let marker = format!("\n[[{name}]]");
    let header = &marker[1..];
    let bytes = input.bytes();
    let at = start(bytes, marker.as_bytes())?;
    let doc = prefix(input.text(0..at)?, name, DeValue::Array(DeArray::new()))?;
    let blocks = split::lines(
        input,
        at..bytes.len(),
        parser,
        marker.as_bytes(),
        |s, base| {
            if let Some(rows) = direct_rows(s, header, &read) {
                return Some((rows, false));
            }
            // A single escape, nested table or uncommon scalar costs one block.
            if !s.starts_with(header) {
                return None;
            }
            let offset = if REBASE_SPANS { base } else { 0 };
            Some((one_key::<Vec<T>>(s, name, offset)?, true))
        },
    )?;
    let general = blocks.iter().filter(|(_, slow)| *slow).count();
    let stats = Stats {
        blocks: blocks.len(),
        general_blocks: general,
        path: if general == 0 {
            Path::Direct
        } else {
            Path::BlockParser
        },
    };
    Some((
        doc,
        Chunks(blocks.into_iter().map(|b| b.0).collect()),
        stats,
    ))
}

/// Fast path for a trailing root array. Every interior cut is immediately
/// after a consumed comma. Comments are deliberately excluded here: the
/// end of a fragment cannot be allowed to terminate an unfinished comment.
pub fn array<'a, D: Deserialize<'a>, T: Field<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'static str,
) -> Option<(D, Chunks<T>, Stats)> {
    if !bare(name) {
        return None;
    }
    let bytes = input.bytes();
    // The target key must still be in the root. Reject any earlier line
    // that might be a table header, even inside a multiline value.
    let mut at = if bytes.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let probe = &bytes[..bytes.len().min(1024 * 1024)];
    loop {
        while matches!(probe.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        let line = probe.get(at..)?;
        if line.starts_with(name.as_bytes())
            && matches!(line.get(name.len()), Some(b' ' | b'\t' | b'='))
        {
            break;
        }
        if line.starts_with(b"[") {
            return None;
        }
        at += memchr::memchr(b'\n', line)? + 1;
    }
    let mut first = &bytes[at + name.len()..];
    let horizontal = |b: &u8| matches!(b, b' ' | b'\t');
    while first.first().is_some_and(horizontal) {
        first = &first[1..];
    }
    first = first.strip_prefix(b"=")?;
    while first.first().is_some_and(horizontal) {
        first = &first[1..];
    }
    first = first.strip_prefix(b"[")?;
    let close = memrchr(b']', bytes)?;
    let mut tail = Cursor::new(input.text(close + 1..bytes.len())?);
    tail.trivia()?;
    if !tail.done() {
        return None;
    }
    let doc = prefix(input.text(0..at)?, name, DeValue::Array(DeArray::new()))?;
    let body = bytes.len() - first.len()..close;
    let parts = split::commas(input, body, parser, |s, _| {
        let mut c = Cursor::new(s);
        c.whitespace();
        let mut result = Vec::new();
        while !c.done() {
            result.push(c.value::<T>()?);
            c.whitespace();
            if c.done() {
                break;
            }
            c.eat(",")?;
            c.whitespace();
        }
        Some(result)
    })?;
    let stats = Stats {
        path: Path::Direct,
        blocks: parts.len(),
        general_blocks: 0,
    };
    Some((doc, Chunks(parts), stats))
}

/// Only merge disjoint subtrees of [name.child]. Duplicate child names
/// may represent either valid later subtables or invalid redefinitions.
pub fn tables<'a, D: Deserialize<'a>, T: Deserialize<'a> + Send>(
    input: Input<'a>,
    parser: Parser,
    name: &'static str,
) -> Option<(D, BTreeMap<String, T>, Stats)> {
    if !bare(name) {
        return None;
    }
    let marker = format!("\n[{name}.");
    let bytes = input.bytes();
    let at = start(bytes, marker.as_bytes())?;
    let doc = prefix(input.text(0..at)?, name, DeValue::Table(DeTable::new()))?;
    let parts = split::lines(
        input,
        at..bytes.len(),
        parser,
        marker.as_bytes(),
        |s, base| {
            // An explicit [name] parent in two fragments could otherwise be
            // redefined even though their child sets are disjoint.
            if !s.starts_with(&marker[1..])
                || s.lines().any(|line| {
                    let line = line.trim_start_matches([' ', '\t']);
                    line.starts_with('[') && !line.starts_with(&marker[1..])
                })
            {
                return None;
            }
            one_key::<BTreeMap<String, T>>(s, name, base)
        },
    )?;
    let stats = Stats {
        path: Path::Tables,
        blocks: parts.len(),
        general_blocks: parts.len(),
    };
    // Bulk-build from ordered runs instead of a separate tree lookup per
    // entry. If any two runs share a key, defer to document-wide semantics.
    let expected: usize = parts.iter().map(BTreeMap::len).sum();
    let mut entries = Vec::with_capacity(expected);
    for part in parts {
        entries.extend(part);
    }
    let map: BTreeMap<_, _> = entries.into_iter().collect();
    (map.len() == expected).then_some((doc, map, stats))
}

impl<'de> TomlDecode<'de> for Table {
    fn accelerated(input: Input<'de>, parser: Parser) -> Option<(Self, Stats)> {
        let bytes = input.bytes();
        if bytes.len() / parser.block_bytes < 2 {
            return None;
        }
        if let Some(pos) = start(bytes, b"\n[[") {
            let from = pos + 2;
            if let Some(n) = memmem::find(&bytes[from..bytes.len().min(from + 256)], b"]]") {
                let key = input.text(from..from + n)?;
                if let Some((mut root, records, stats)) =
                    decode_rows::<Table, Value, false>(input, parser, key, |_| None)
                {
                    root.insert(key.to_owned(), Value::Array(records.into_vec()));
                    return Some((root, stats));
                }
            }
        }
        // All cuts must be headers. Never merge partial tables by overwriting.
        let parts = split::lines(input, 0..bytes.len(), parser, b"\n[", |s, base| {
            if base != 0 && !s.starts_with('[') {
                return None;
            }
            toml::from_str::<Table>(s).ok()
        })?;
        let stats = Stats {
            path: Path::Tables,
            blocks: parts.len(),
            general_blocks: parts.len(),
        };
        let mut output = Table::new();
        for part in parts {
            for (k, v) in part {
                if output.insert(k, v).is_some() {
                    return None;
                }
            }
        }
        Some((output, stats))
    }
}

impl<'de> TomlDecode<'de> for Value {
    fn accelerated(input: Input<'de>, parser: Parser) -> Option<(Self, Stats)> {
        let (table, stats) = Table::accelerated(input, parser)?;
        // The Value visitor has special treatment for private datetime keys.
        if table.contains_key("$__toml_private_datetime") {
            return None;
        }
        Some((Value::Table(table), stats))
    }
}
