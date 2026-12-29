//! Equivalent borrowed schema for toml-spanner's native derive.
use std::hint::black_box;
use toml_spanner::{Arena, Context, Failed, FromToml, Item, Toml};

#[derive(Toml)]
struct Document<'a> {
    title: &'a str,
    owner: Owner<'a>,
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
    let mut doc = toml_spanner::parse(std::str::from_utf8(input).unwrap(), &arena).unwrap();
    if typed {
        black_box(doc.to::<Document>().unwrap()).record.len()
    } else {
        black_box(&doc)["record"].as_array().unwrap().len()
    }
}

pub fn verify(input: &[u8], reference: &super::VecDoc<'_>) {
    let arena = Arena::new();
    let mut parsed = toml_spanner::parse(std::str::from_utf8(input).unwrap(), &arena).unwrap();
    let actual = parsed.to::<Document>().unwrap();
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
