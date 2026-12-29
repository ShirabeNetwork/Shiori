//! Equivalent borrowed schema for toml-spanner's native derive.
use rayon::prelude::*;
use std::hint::black_box;
use toml_spanner::{Arena, Context, Failed, FromToml, Item, Toml};

#[derive(Toml)]
struct Document<'a> {
    title: &'a str,
    owner: Owner<'a>,
    record: Vec<Record<'a>>,
}

#[derive(Toml)]
struct Rows<'a> {
    record: Vec<Record<'a>>,
}

#[derive(Toml)]
struct Owner<'a> {
    name: &'a str,
    created: Timestamp,
}

#[derive(Toml)]
struct Record<'a> {
    id: u64,
    name: &'a str,
    email: &'a str,
    active: bool,
    balance: f64,
    signup_date: Timestamp,
    tags: [&'a str; 2],
}

struct Timestamp(toml_spanner::DateTime);

impl<'de> FromToml<'de> for Timestamp {
    fn from_toml(ctx: &mut Context<'de>, item: &Item<'de>) -> Result<Self, Failed> {
        item.as_datetime()
            .copied()
            .map(Self)
            .ok_or_else(|| ctx.push_error(item.expected(&"datetime")))
    }
}

pub fn parse(input: &[u8], typed: bool) -> usize {
    let arena = Arena::new();
    let mut doc = toml_spanner::parse(simdutf8::basic::from_utf8(input).unwrap(), &arena).unwrap();
    if typed {
        black_box(doc.to::<Document>().unwrap()).record.len()
    } else {
        black_box(&doc)["record"].as_array().unwrap().len()
    }
}

// The Rayon adapters assume the generated fixtures have clean boundaries.
fn cuts(input: &[u8], block: usize) -> Vec<usize> {
    let marker = memchr::memmem::Finder::new(b"\n[[record]]\n");
    assert!(block > 0);
    // The padded fixture has a long comment suffix. Search each gap once
    // and attach a headerless tail to the last populated block.
    let mut cuts = vec![0];
    let mut next = block;
    while next < input.len() {
        let Some(delta) = marker.find(&input[next - 1..]) else {
            break;
        };
        let cut = next + delta;
        cuts.push(cut);
        next = (cut / block + 1) * block;
    }
    cuts.push(input.len());
    cuts
}

// For a reduction, let workers drop their own arena immediately. There
// is no need to collect or merge borrowed rows across blocks.
pub fn count_active_team(input: &[u8], block: usize) -> usize {
    // Like the Serde projection, skip the file's title and owner.
    #[derive(Toml)]
    #[toml(ignore_unknown_fields)]
    struct Selection<'a> {
        record: Vec<Record<'a>>,
    }

    cuts(input, block)
        .par_windows(2)
        .map(|pair| {
            let arena = Arena::new();
            let text = simdutf8::basic::from_utf8(&input[pair[0]..pair[1]]).unwrap();
            let mut doc = toml_spanner::parse(text, &arena).unwrap();
            doc.to::<Selection>()
                .unwrap()
                .record
                .iter()
                .filter(|r| r.active && r.tags[0] == "team")
                .count()
        })
        .sum()
}

// Keep every arena alive until the borrowed, ordered Vec is consumed.
pub fn split(input: &[u8], block: usize, reference: Option<&super::VecDoc<'_>>) -> usize {
    let cuts = cuts(input, block);
    let mut arenas: Vec<_> = (1..cuts.len()).map(|_| Arena::new()).collect();
    let mut parts: Vec<_> = arenas
        .par_iter_mut()
        .enumerate()
        .map(|(i, arena)| {
            let text = simdutf8::basic::from_utf8(&input[cuts[i]..cuts[i + 1]]).unwrap();
            let mut doc = toml_spanner::parse(text, arena).unwrap();
            if i == 0 {
                let first = doc.to::<Document>().unwrap();
                (Some((first.title, first.owner)), first.record)
            } else {
                (None, doc.to::<Rows>().unwrap().record)
            }
        })
        .collect();
    let (title, owner) = parts[0].0.take().unwrap();
    let mut record = Vec::with_capacity(parts.iter().map(|(_, rows)| rows.len()).sum());
    for (_, mut rows) in parts {
        record.append(&mut rows);
    }
    let actual = black_box(Document {
        title,
        owner,
        record,
    });
    if let Some(expected) = reference {
        compare(&actual, expected);
    }
    actual.record.len()
}

pub fn verify(input: &[u8], reference: &super::VecDoc<'_>, block: usize) {
    let arena = Arena::new();
    let mut parsed =
        toml_spanner::parse(simdutf8::basic::from_utf8(input).unwrap(), &arena).unwrap();
    let actual = parsed.to::<Document>().unwrap();
    compare(&actual, reference);
    drop(actual);
    drop(arena);
    split(input, block, Some(reference));
}

fn compare(actual: &Document<'_>, reference: &super::VecDoc<'_>) {
    assert_eq!(actual.title, reference.title);
    assert_eq!(actual.owner.name, reference.owner.name);
    assert_eq!(
        actual.owner.created.0,
        reference
            .owner
            .created
            .to_string()
            .parse::<toml_spanner::DateTime>()
            .unwrap()
    );
    assert_eq!(actual.record.len(), reference.record.len());
    for (a, b) in actual.record.iter().zip(&reference.record) {
        assert_eq!(
            (a.id, a.name, a.email, a.active, a.balance, a.tags),
            (b.id, b.name, b.email, b.active, b.balance, b.tags)
        );
        assert_eq!(
            a.signup_date.0,
            b.signup_date
                .to_string()
                .parse::<toml_spanner::DateTime>()
                .unwrap()
        );
    }
}
