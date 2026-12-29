//! A generated decode must never deserialize a real row on any execution
//! path. Serde may still deserialize metadata, including an empty placeholder.
use serde::{Deserialize, Deserializer};
use shiori_parse::{Parser, Path, TomlDecode, TomlRow};

#[derive(Debug, TomlRow)]
struct Probe {
    id: u64,
    name: String,
}

impl<'de> Deserialize<'de> for Probe {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        panic!("direct row reached Serde")
    }
}

#[derive(Debug, Deserialize, TomlDecode)]
struct Records {
    #[parallel(rows)]
    item: Vec<Probe>,
}

#[test]
fn no_record_block_or_document_retry() {
    let head = "[[item]]\nid = 0xff\nname = \"a\\n\\u96EA\"\n".repeat(66);
    for block in [1, 64, 4096] {
        let parser = Parser::default().block_bytes(block);
        let (doc, stats) = parser.parse_str::<Records>(&head).unwrap();
        assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
        assert_eq!(doc.item.len(), 66);
        assert!(doc.item.iter().all(|r| r.id == 255 && r.name == "a\n雪"));
        for tail in [
            "[[item]]\nid = 3\nname = \"\\q\"",
            "[[item]]\nid = 3\nname = 1",
            "[[item]]\nid = 3\nname = 'ok'\nid = 4",
            "[other]\nvalue = 1",
        ] {
            let input = format!("{head}{tail}");
            assert!(parser.parse_slice::<Records>(input.as_bytes()).is_err());
            assert!(parser.rows::<Probe>("item", &input).count().is_err());
            assert!(
                parser
                    .stream::<Probe>("item", input.as_bytes())
                    .batch_bytes(160)
                    .count()
                    .is_err()
            );
        }
        let other_layout = "item = [{id = 1, name = 'x'}]";
        assert!(parser.parse_str::<Records>(other_layout).is_err());
        assert!(parser.rows::<Probe>("item", other_layout).count().is_err());
        assert!(
            parser
                .stream::<Probe>("item", other_layout.as_bytes())
                .count()
                .is_err()
        );
    }
}

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Matrix {
    #[parallel(array)]
    samples: Vec<Vec<i64>>,
}

#[test]
fn commas_in_nested_arrays_and_comments_are_not_cuts() {
    let input = format!(
        "samples = [\n{}] # ]\n",
        "[1, 0b11, # ,]\"'\n -2, 9_000], # , ]\r\n".repeat(53)
    );
    let expected = toml::from_str::<Matrix>(&input).unwrap();
    for block in [1, 3, 7, 16, 29, 42, 256, 4096] {
        let parser = Parser::default().block_bytes(block);
        let (doc, stats) = parser.parse_str::<Matrix>(&input).unwrap();
        assert_eq!(doc, expected);
        assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
        for tail in [" # ]", ",]", " #\0\n]", "\r]", "[0]]]", "] trailing"] {
            let invalid = format!("samples=[[1],[2],{tail}");
            assert!(toml::from_str::<Matrix>(&invalid).is_err());
            assert!(
                parser.parse_str::<Matrix>(&invalid).is_err(),
                "{block}: {invalid:?}"
            );
        }
    }
}

#[test]
fn scalar_array_never_retries_with_the_general_grammar() {
    #[derive(Debug, PartialEq)]
    struct Number(i32);
    impl<'de> Deserialize<'de> for Number {
        fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
            panic!("typed array element reached Serde")
        }
    }
    impl<'a> shiori_parse::__private::Field<'a> for Number {
        fn read(c: &mut shiori_parse::__private::Cursor<'a>) -> Option<Self> {
            c.value().map(Self)
        }
    }
    #[derive(Debug, Deserialize, TomlDecode)]
    struct List {
        #[parallel(array)]
        values: Vec<Number>,
    }
    let parser = Parser::default().block_bytes(5);
    let (doc, stats) = parser.parse_str::<List>("values = [1,2,3,4,0xF]").unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert_eq!(doc.values.last(), Some(&Number(15)));
    assert!(parser.parse_str::<List>("values = [1,2,3,'bad']").is_err());
}

#[test]
fn unknown_assignments_are_checked_without_restarting_a_record() {
    let extra = r#"info = { nested = [0x2, 1_000, "a\\b", { ok = true }] }"#;
    let input = format!("[[item]]\nid = 42\n{extra}\n'name' = 'x'\n");
    let (doc, stats) = Parser::default().parse_str::<Records>(&input).unwrap();
    assert_eq!(doc.item[0].name, "x");
    assert_eq!(stats.general_blocks, 0);
    for tail in [
        "'info'=1",
        "id=32",
        "x={key=1,key=2}",
        "other='unterminated",
    ] {
        let bad = format!("{input}{tail}");
        assert!(toml::from_str::<toml::Table>(&bad).is_err());
        assert!(shiori_parse::from_str::<Records>(&bad).is_err());
    }
}

#[test]
fn dynamic_documents_select_the_grammar_scope_before_parsing() {
    let text = "[[item]]\nid = 5\nname = 'a'\n".repeat(20_000);
    let parser = Parser::default();
    let (doc, stats) = parser.parse_str::<shiori_parse::Table>(&text).unwrap();
    assert_eq!(doc["item"].as_array().unwrap().len(), 20_000);
    assert_eq!(stats.path, Path::BlockParser);
    assert!(stats.blocks > 1);
    let alias = format!("[['item']]\nid = 0\n{text}");
    let (doc, _) = parser.parse_str::<shiori_parse::Table>(&alias).unwrap();
    assert_eq!(doc["item"].as_array().unwrap().len(), 20_001);
    let mixed = format!("{text}[other]\nid = 6\n");
    let (doc, stats) = parser.parse_str::<shiori_parse::Value>(&mixed).unwrap();
    assert_eq!(doc["other"]["id"].as_integer(), Some(6));
    assert_eq!(stats.path, Path::Reference);
    assert!(
        parser
            .parse_str::<shiori_parse::Table>(&format!("{text}id = 6"))
            .is_err()
    );
}

#[test]
fn independent_maps_do_not_cut_inside_metadata_or_multiline_values() {
    use std::collections::BTreeMap;
    #[derive(Debug, Deserialize, TomlDecode, PartialEq)]
    struct Group {
        #[parallel(tables)]
        group: BTreeMap<String, shiori_parse::Table>,
    }
    let text = (0..100)
        .map(|i| format!("[group.t{i}]\na='''\n[group.fake]\n'''\nb=[\n[2,3],\n]\n"))
        .collect::<String>();
    let text = format!("title = '''\n[group.fake]\n'''\n{text}");
    let expected = toml::from_str::<Group>(&text).unwrap();
    for size in [1, 23, 100, 1024] {
        let (got, stats) = Parser::default()
            .block_bytes(size)
            .parse_str::<Group>(&text)
            .unwrap();
        assert_eq!(got, expected);
        assert!(stats.blocks > 1);
    }
}
