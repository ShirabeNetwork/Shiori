use serde::Deserialize;
use shiori_parse::{Chunks, Datetime, Parser, Path, Table, TomlDecode, TomlRow};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize, TomlRow, PartialEq)]
#[serde(deny_unknown_fields)]
struct Item {
    id: u32,
    #[serde(rename = "full-name")]
    label: String,
    #[serde(default)]
    active: bool,
    extra: Option<i16>,
}
#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct List {
    #[serde(default)]
    title: String,
    #[parallel(rows)]
    item: Vec<Item>,
}

fn compare<T>(s: &str)
where
    T: for<'a> TomlDecode<'a> + PartialEq + std::fmt::Debug,
{
    let expected = toml::from_str::<T>(s);
    for size in (1..=64).chain([127, 211, 4096]) {
        let parser = Parser::default().block_bytes(size);
        for actual in [
            parser.parse_str::<T>(s),
            parser.parse_slice::<T>(s.as_bytes()),
        ] {
            match (&expected, actual) {
                (Ok(want), Ok((got, _))) => assert_eq!(want, &got, "size {size}, {s}"),
                // Direct decoders diagnose their own errors. Only the
                // explicit grammar plans use the reference error wording.
                (Err(_), Err(got)) => {
                    assert!(!got.message().is_empty());
                    assert!(got.span().is_none_or(|span| span.start <= s.len()));
                }
                (want, got) => panic!("size {size}, {s}: expected {want:?}, got {got:?}"),
            }
        }
    }
}

#[test]
fn ordered_and_permuted_rows() {
    let mut s = "title='table test'\r\n".to_owned();
    for i in 0..500 {
        if i % 2 == 0 {
            s.push_str(&format!(
                "[[item]]\nid = {i}\nfull-name = \"A#β\"\nactive = false\nextra = -5\n"
            ));
        } else {
            s.push_str(&format!(
                "[[item]] # \"\r\nfull-name='東京'\r\n id\t= {i} # '[[item]]'\r\n"
            ));
        }
    }
    let (doc, stats) = Parser::default()
        .block_bytes(512)
        .parse_slice::<List>(s.as_bytes())
        .unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert!(stats.blocks > 10);
    assert_eq!(doc, toml::from_str::<List>(&s).unwrap());
    assert!(doc.item.iter().enumerate().all(|(i, x)| x.id == i as u32));
}

#[test]
fn single_and_multiline_strings_stay_in_the_generated_decoder() {
    let base = "[[item]]\nid = 5\nfull-name = 'text'\n".repeat(90);
    let s = format!("{base}[[item]]\nid = 6\nfull-name = \"a\\n\\u00e9\"\n{base}");
    let (doc, stats) = Parser::default()
        .block_bytes(256)
        .parse_str::<List>(&s)
        .unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert_eq!(stats.general_blocks, 0);
    assert_eq!(doc.item[90].label, "a\né");
    assert_eq!(doc, toml::from_str::<List>(&s).unwrap());

    let s = format!("{base}[[item]]\nid = 6\nfull-name = '''a\né'''\n{base}");
    let (doc, stats) = Parser::default()
        .block_bytes(256)
        .parse_str::<List>(&s)
        .unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert_eq!(stats.general_blocks, 0);
    assert_eq!(doc, toml::from_str::<List>(&s).unwrap());
}

#[test]
fn faux_headers_and_conflicts() {
    let good = "[[item]]\nid=1\nfull-name='a'\n";
    for head in [
        "title = \"\"\"\n[[item]]\n# \\\"\"\"\nstill a string\"\"\"\"\"\n",
        "title = '''a\n[[item]]\nb'''''\r\n",
        "title = \"\\U0001F345\"\n",
        "other = [\n[true],\n[[1]],\n[\"a\"]]\n",
        "[item.child]\nx=3\n",
        "item=[]\n",
        "item={id=5}\n",
        "\"item\"=[]\n",
        "item.x=0\n",
        "item=2\n",
        "title='x'\ntitle='a'\n",
        "\u{feff}title='ok'\n",
        "title='a'\r",
    ] {
        compare::<List>(&format!("{head}{good}{good}"));
    }
    for body in [
        "id=3\nfull-name=\"\"\"one\n[[item]]\nend\"\"\"\n",
        "id=3\nfull-name='''one\n[[item]]\nend'''\n",
        "id=3\nfull-name='a'\nextra = -32769\n",
        "id=3\nfull-name='a'\n\"id\"=2\n",
        "id=03\nfull-name='a'\n",
        "id=3\nfull-name='a' #\u{7f}\n",
        "id=3\nfull-name='a\u{0}'\n",
        "id=3\nfull-name='x'\ractive=true\n",
        "id=3\nfull-name='x'\nactive=true\nactive=false\n",
        "id=4\n",
        "id=3\nfull-name='b'\n[other]\nz=1\n[other]\n",
    ] {
        compare::<List>(&format!("{good}[[item]]\n{body}{good}"));
    }
    let mixed = format!("{good}[other]\nz=1\n{good}");
    assert!(toml::from_str::<List>(&mixed).is_ok());
    assert!(shiori_parse::from_str::<List>(&mixed).is_err());
    let mut invalid = good.repeat(12).into_bytes();
    invalid[24] = 0xfe;
    assert!(
        Parser::default()
            .block_bytes(80)
            .parse_slice::<List>(&invalid)
            .is_err()
    );
}

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Values {
    #[parallel(array)]
    values: Vec<i64>,
}
#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Strings {
    #[parallel(array)]
    values: Vec<String>,
}

#[test]
fn array_seams() {
    for s in [
        "1,2,-3,4,0,5, +6,",
        "1,,2",
        "1, ,2",
        ",3",
        "1\r2",
        "-02",
        "9 8",
        "",
        "1, # 2,\n3",
        "0x12,1_000",
        "1,\n2,\r\n3,\n",
        "1,\n,",
        "9223372036854775808",
        "1,2,# comma,4,\n5",
        "01",
    ] {
        compare::<Values>(&format!("values = [{s}]\n"));
    }
    for s in [
        "'x,y', 'z'",
        "'a', \"a,b\", \"中文\",",
        "'x', \"x\\n\", 'q'",
        "'''\n,,\n''', 'q'",
        "'a',, 'b'",
        "'a',# 'b',\n'c'",
        "\"a,\n\", 't'",
    ] {
        compare::<Strings>(&format!("values = [{s}]\n"));
    }
    let s = format!("values = [{}]", "1,2,3,".repeat(500));
    let (doc, stats) = Parser::default()
        .block_bytes(128)
        .parse_str::<Values>(&s)
        .unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert!(stats.blocks > 1);
    assert_eq!(doc.values.len(), 1500);
}

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Groups {
    #[parallel(tables)]
    group: BTreeMap<String, Table>,
}

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Nested {
    #[parallel(serde_rows)]
    item: Vec<Table>,
}

#[test]
fn namespace_and_duplicate_rules() {
    let mut s = String::new();
    for i in 0..120 {
        s.push_str(&format!("[group.t{i}]\na = 4\n"));
    }
    let (got, stats) = Parser::default()
        .block_bytes(128)
        .parse_str::<Groups>(&s)
        .unwrap();
    assert_eq!(stats.path, Path::Tables);
    assert_eq!(got.group.len(), 120);
    for tail in [
        "[group.t0]\nb=5\n",
        "[group.t0.sub]\nb=4\n",
        "[group.'t0']\nx=1\n",
    ] {
        let doc = format!("{s}{tail}");
        let got = Parser::default().block_bytes(128).parse_str::<Groups>(&doc);
        assert_eq!(
            toml::from_str::<Groups>(&doc).is_ok(),
            tail.contains(".sub")
        );
        let error = got.expect_err("the map plan requires disjoint children");
        assert!(error.message().contains("child table"));
        assert!(error.span().unwrap().start > 0);
    }
    for s in [
        "[[item]]\na=1\n[other]\nid=4\n[item.sub]\nb=3\n[[item]]\na=2",
        "[[item]]\na=1\n[[item.sub]]\nb=2\n[[item]]\na=3\n[[item.sub]]\nb=4",
        "[[item]]\na=1\n[item.sub]\nb=3\n[item.sub]\nc=4",
        "[[item]]\na=1\n[item]\nb=2",
        "[[item]]\na=1\n[[item]]\ntext='''\n[[item]]\n'''\n",
        "x = [\n[[1]],\n[true],\n[\"a\"]]\n[[item]]\na = 1",
    ] {
        if s.contains("[other]") {
            // Even explicitly parsed Serde blocks must own a single subtree.
            assert!(toml::from_str::<Nested>(s).is_ok());
            assert!(shiori_parse::from_str::<Nested>(s).is_err());
        } else {
            compare::<Nested>(s);
        }
        compare::<Table>(s);
    }
}

#[derive(Debug, Deserialize, TomlRow, PartialEq)]
struct Numbers {
    x: f64,
    d: Datetime,
    a: [u8; 2],
    list: Vec<String>,
}
#[derive(Debug, Deserialize, TomlDecode)]
struct Batch {
    #[parallel(rows)]
    row: Chunks<Numbers>,
}

#[test]
fn numbers_and_chunk_iteration() {
    let s = "[[row]]\nx = 2.45\nd = 2024-02-29\na = [1,2,]\nlist = ['a','b']\n".repeat(50);
    let (doc, stats) = Parser::default()
        .block_bytes(200)
        .parse_str::<Batch>(&s)
        .unwrap();
    assert_eq!(stats.path, Path::Direct);
    assert!(doc.row.as_chunks().len() > 1);
    assert!(
        doc.row
            .iter()
            .eq(toml::from_str::<Batch>(&s).unwrap().row.iter())
    );
    assert_eq!(doc.row.into_vec().len(), 50);
    for bad in ["2025-02-29", "2024-02-30", "2024-13-01", "2024-00-01"] {
        assert!(shiori_parse::from_str::<Batch>(&s.replace("2024-02-29", bad)).is_err());
    }
}

#[test]
fn explicit_parent_is_not_reopenable_across_blocks() {
    let mut s = String::new();
    for i in 0..96 {
        s.push_str(&format!("[group.t{i}]\na = {i}\n"));
        if i == 4 || i == 90 {
            s.push_str("[group]\n");
        }
    }
    assert!(toml::from_str::<Groups>(&s).is_err());
    let err = Parser::default()
        .block_bytes(128)
        .parse_str::<Groups>(&s)
        .unwrap_err();
    // A strict plan stops at the first header that breaks its contract.
    assert_eq!(err.span().unwrap().start, s.find("[group]").unwrap());
}

#[test]
fn span_offsets_are_document_relative() {
    #[derive(Debug, Deserialize)]
    struct SpannedRow {
        x: toml::Spanned<u32>,
    }
    #[derive(Debug, Deserialize, TomlDecode)]
    struct Spans {
        #[parallel(serde_rows)]
        rows: Vec<SpannedRow>,
    }
    let text = format!("version = 1\n{}", "[[rows]]\nx = 120\n".repeat(80));
    let (doc, stats) = Parser::default()
        .block_bytes(128)
        .parse_str::<Spans>(&text)
        .unwrap();
    assert!(stats.blocks > 1);
    let whole = toml::from_str::<Spans>(&text).unwrap();
    for (row, expected) in doc.rows.iter().zip(&whole.rows) {
        assert_eq!(row.x.span(), expected.x.span());
        assert_eq!(&text[row.x.span()], "120");
    }
}

#[test]
fn multiline_false_header_is_never_a_block_boundary() {
    let base = "[[item]]\nid=7\nfull-name='z'\n".repeat(100);
    let s = format!(
        "{base}[[item]]\nid=8\nfull-name='''{}\n[[item]]\n{}'''\n{base}",
        "x".repeat(320),
        "y".repeat(140)
    );
    let (doc, stats) = Parser::default()
        .block_bytes(256)
        .parse_str::<List>(&s)
        .unwrap();
    assert!(stats.blocks > 10, "{stats:?}");
    assert_eq!(stats.path, Path::Direct);
    assert_eq!(doc, toml::from_str::<List>(&s).unwrap());
    assert_eq!(doc.item.len(), 201);
}

#[test]
fn float_overflow_and_calendar_validation() {
    #[derive(Debug, Deserialize, TomlDecode, PartialEq)]
    struct Floats {
        #[parallel(array)]
        values: Vec<f64>,
    }
    let too_big = "9".repeat(312);
    compare::<Floats>(&format!("values = [1.01, {too_big}.0]"));
    for spelling in ["01.1", "-0.0", "1.2e30", ".2", "1.", "+1.02", "1.00.00"] {
        compare::<Floats>(&format!("values = [1.01, {spelling}]"));
    }
    #[derive(Debug, Deserialize, TomlDecode, PartialEq)]
    struct Dates {
        #[parallel(array)]
        date: Vec<Datetime>,
    }
    for y in [0, 100, 400, 1900, 1999, 2000, 2024, 2100, 9999] {
        for m in 0..=13 {
            for d in [0, 1, 28, 29, 30, 31, 32] {
                let t = format!("date=[{y:04}-{m:02}-{d:02}]");
                assert_eq!(
                    shiori_parse::from_str::<Dates>(&t).ok(),
                    toml::from_str::<Dates>(&t).ok(),
                    "{t}"
                );
            }
        }
    }
}

#[test]
fn arrays_must_belong_to_root() {
    #[derive(Debug, Deserialize, TomlDecode, PartialEq)]
    struct Doc {
        version: u8,
        #[parallel(array)]
        values: Vec<u16>,
    }
    let text = format!(
        "\u{feff}# notes\r\nversion = 4\r\n  values = [{}] # end\n",
        "42, ".repeat(512)
    );
    let (doc, stats) = Parser::default()
        .block_bytes(128)
        .parse_str::<Doc>(&text)
        .unwrap();
    assert_eq!(doc.values.len(), 512);
    assert_eq!(stats.path, Path::Direct);
    assert!(stats.blocks > 1);
    compare::<Doc>("version = 4\n[other]\nvalues = [4,5,6]");
    compare::<Doc>("version = 4\n'values' = []\nvalues = [4,5,6]");
    compare::<Doc>("version = 4\nvalues = [4,5,6] # ]");
    compare::<Doc>("version = 4\nvalues = [4,5,6] bad");
    compare::<Doc>("version = 4\nvalues = [4,5,6]\nversion = 5");
    compare::<Doc>("version = 4\nvalues = [4,5,6] # newline\ngarbage");
    compare::<Doc>("version = 4\nvalues = [4,5,6] # trailing\r");
}

#[test]
fn single_byte_changes_preserve_acceptance_and_output() {
    fn mutate<T: for<'a> TomlDecode<'a> + PartialEq + std::fmt::Debug>(fixture: &[u8]) {
        let p = Parser::default().block_bytes(29);
        let mut bytes = fixture.to_vec();
        for pos in 0..bytes.len() {
            for b in b"\x00\t\n\r \"'#,.0=AB[]\\_\x7f\xff" {
                bytes[pos] = *b;
                let wanted = toml::from_slice::<T>(&bytes);
                let got = p.parse_slice::<T>(&bytes).map(|d| d.0);
                // Changing the second header can introduce another table,
                // a layout the direct row plan deliberately rejects.
                if fixture.starts_with(b"[[item]]")
                    && wanted.is_ok()
                    && let Some(at) = memchr::memmem::rfind(fixture, b"[[item]]")
                    && (at..at + 8).contains(&pos)
                    && *b != fixture[pos]
                {
                    assert!(got.is_err(), "unexpected second header at {pos}");
                    continue;
                }
                assert_eq!(
                    wanted.ok(),
                    got.ok(),
                    "position {pos}, byte {b}, {:?}",
                    String::from_utf8_lossy(&bytes)
                );
            }
            bytes[pos] = fixture[pos];
        }
    }
    mutate::<List>(b"[[item]]\nid = 14\nfull-name = \"abc\"\nactive = true\nextra = -5\n[[item]]\nid=7\nfull-name='z'\n");
    mutate::<Values>(
        b"values = [1234,5678, 901, 115, 39, 2001, 2002, 0, 1, 2, 33, -10, 5,]\n#tail",
    );
    mutate::<Strings>(b"values = ['a', 'b', \"c\", 'e', \"012,345\", 'h', 'i', 'j', 'k', 'z']");
}
