use shiori_parse::{Parser, Table};
use std::collections::BTreeSet;

#[test]
fn toml_1_1_acceptance_and_differential() {
    let files: BTreeSet<_> = toml_test_data::version("1.1.0")
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    let mut ran = 0;
    for case in toml_test_data::valid().filter(|v| files.contains(v.name())) {
        let expected = toml::from_slice::<Table>(case.fixture())
            .unwrap_or_else(|e| panic!("reference {:?}: {e}", case.name()));
        for block in [7, 37] {
            let (got, _) = Parser::default()
                .block_bytes(block)
                .parse_slice::<Table>(case.fixture())
                .unwrap_or_else(|e| panic!("{:?}: {e}", case.name()));
            // The ordinary equality operator considers NaN unequal to itself.
            assert_eq!(
                format!("{got:?}"),
                format!("{expected:?}"),
                "{:?}",
                case.name()
            );
        }
        ran += 1;
    }
    for case in toml_test_data::invalid().filter(|v| files.contains(v.name())) {
        let expected = toml::from_slice::<Table>(case.fixture())
            .expect_err("reference accepted an invalid document");
        for block in [7, 37] {
            let got = Parser::default()
                .block_bytes(block)
                .parse_slice::<Table>(case.fixture())
                .unwrap_err();
            assert_eq!(
                (got.span(), got.message()),
                (expected.span(), expected.message()),
                "diagnostic mismatch for {:?} at {block}",
                case.name()
            );
        }
        ran += 1;
    }
    assert!(ran > 600);
    assert_eq!(ran, files.len());
    println!("{ran} TOML 1.1 cases at two partition sizes");
}
