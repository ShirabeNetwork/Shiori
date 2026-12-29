use par_toml::{Parser, TomlDecode, TomlRow};
use serde::Deserialize;
use shiori_edit::Editor;
use std::{collections::BTreeSet, fs, ops::ControlFlow};

#[derive(TomlRow, Deserialize, Debug, PartialEq)]
struct Row {
    value: String,
}

#[derive(TomlDecode, Deserialize, Debug, PartialEq)]
struct Strings {
    #[parallel(rows)]
    row: Vec<Row>,
}

#[test]
fn official_string_literals_inside_typed_rows() {
    let files: BTreeSet<_> = toml_test_data::version("1.1.0").collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let mut input = String::new();
    for case in toml_test_data::valid().filter(|v| files.contains(v.name())) {
        let bytes = case.fixture();
        fs::write(&path, bytes).unwrap();
        Editor::open(&path)
            .unwrap()
            .scan(|a| {
                let raw = &bytes[a.value.start as usize..a.value.end as usize];
                if matches!(raw.first(), Some(b'\'' | b'"')) {
                    input.push_str("[[row]]\nvalue = ");
                    input.push_str(std::str::from_utf8(raw).unwrap());
                    input.push('\n');
                }
                ControlFlow::Continue(())
            })
            .unwrap();
    }
    let reference = toml::from_str::<Strings>(&input).unwrap();
    assert!(reference.row.len() > 100);
    for size in [1, 7, 37, 64, 256, 4096] {
        let (actual, _) = Parser::default()
            .block_bytes(size)
            .parse_slice::<Strings>(input.as_bytes())
            .unwrap();
        assert_eq!(actual, reference);
    }
    println!("{} string literals in typed rows", reference.row.len());
}
