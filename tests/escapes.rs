use serde::Deserialize;
use shiori_edit::Editor;
use shiori_parse::{Parser, TomlDecode, TomlRow};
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

#[derive(TomlDecode, Deserialize, Debug, PartialEq)]
struct Inline {
    #[parallel(inline)]
    values: Vec<Row>,
}

#[test]
fn official_string_literals_inside_typed_rows() {
    let files: BTreeSet<_> = toml_test_data::version("1.1.0").collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let mut input = String::new();
    let mut inline = String::from("values = [");
    for case in toml_test_data::valid().filter(|v| files.contains(v.name())) {
        let bytes = case.fixture();
        fs::write(&path, bytes).unwrap();
        Editor::open(&path)
            .unwrap()
            .scan(|a| {
                let raw = &bytes[a.value.start as usize..a.value.end as usize];
                if matches!(raw.first(), Some(b'\'' | b'"')) {
                    input.push_str("[[row]]\nvalue = ");
                    let literal = std::str::from_utf8(raw).unwrap();
                    input.push_str(literal);
                    inline.push_str("{value=");
                    inline.push_str(literal);
                    inline.push_str("},");
                    input.push('\n');
                }
                ControlFlow::Continue(())
            })
            .unwrap();
    }
    inline.push(']');
    let reference = toml::from_str::<Strings>(&input).unwrap();
    assert!(reference.row.len() > 100);
    assert_eq!(
        toml::from_str::<Inline>(&inline).unwrap().values,
        reference.row
    );
    for size in [1, 7, 37, 64, 256, 4096] {
        let parser = Parser::default().block_bytes(size);
        let (actual, stats) = parser.parse_slice::<Strings>(input.as_bytes()).unwrap();
        assert_eq!(actual, reference);
        assert_eq!(stats.path, shiori_parse::Path::Direct, "block size {size}");
        let (actual, stats) = parser.parse_slice::<Inline>(inline.as_bytes()).unwrap();
        assert_eq!(actual.values, reference.row);
        assert_eq!(stats.general_blocks, 0);
        let mut next = reference.row.iter();
        let stats = parser
            .inline_rows::<Row>("values", &inline)
            .for_each_ordered(|_, row| assert_eq!(Some(&row), next.next()))
            .unwrap();
        assert!(next.next().is_none());
        assert_eq!(stats.general_rows, 0);
        let mut next = reference.row.iter();
        let stats = parser
            .inline_stream::<Row>("values", inline.as_bytes())
            .batch_bytes(4096)
            .for_each_ordered(|_, row| assert_eq!(Some(&row), next.next()))
            .unwrap();
        assert!(next.next().is_none());
        assert_eq!(stats.general_rows, 0);
        // A bad boundary must not make a consumer observe even one
        // speculative record. Compare at the point of delivery.
        let mut next = reference.row.iter();
        let stats = parser
            .rows::<Row>("row", &input)
            .for_each_ordered(|_, row| assert_eq!(Some(&row), next.next()))
            .unwrap();
        assert!(next.next().is_none());
        assert_eq!(stats.general_rows, 0, "block size {size}");
        let mut next = reference.row.iter();
        let stats = parser
            .stream::<Row>("row", input.as_bytes())
            .batch_bytes(4096)
            .for_each_ordered(|_, row| assert_eq!(Some(&row), next.next()))
            .unwrap();
        assert!(next.next().is_none());
        assert_eq!(stats.general_rows, 0, "block size {size}");
    }
    println!("{} string literals in typed rows", reference.row.len());
}

#[test]
fn escapes_and_multiline_delimiters_cross_word_and_window_edges() {
    use std::borrow::Cow;
    #[derive(Deserialize, TomlRow)]
    struct Mixed<'a> {
        #[serde(borrow)]
        value: Cow<'a, str>,
    }
    let mut text = String::new();
    for pad in 0..32 {
        let prefix = "x".repeat(pad);
        for n in [0, 1, 2, 7, 8, 15, 16, 17, 31, 32, 63, 64, 127] {
            let run = "\\".repeat(n);
            let tail = if n % 2 == 0 { "" } else { "雪\"" };
            text.push_str(&format!(
                "[[row]]\nvalue = \"{prefix}{run}\"{tail} # \\\\\"\n"
            ));
            let tail = if n % 2 == 0 { "" } else { "\"\"" };
            text.push_str(&format!(
                "[[row]]\nvalue = \"\"\"\r\n{prefix}{run}\"\"\"{tail}\n"
            ));
        }
        for content in [
            r#"\b\t\n\f\r\e\x00\xFF\u96EA\U0001f345\"\\"#,
            "\\ \t\r\n  \r\n   \tvalue\\\n ",
            "\n[[row]]\nvalue = \"fake\"\n",
            "x\r\n雪\t🍅\\u0000",
        ] {
            text.push_str(&format!("[[row]]\nvalue = \"\"\"{prefix}{content}\"\"\"\n"));
        }
        text.push_str(&format!(
            "[[row]]\nvalue = '''{prefix}\\n\\xGG\n[[row]]\n'''''\n"
        ));
    }
    let reference = toml::from_str::<Strings>(&text).unwrap();
    let parser = Parser::default().block_bytes(128);
    let mut next = reference.row.iter();
    let stats = parser
        .stream::<Mixed>("row", text.as_bytes())
        .batch_bytes(501)
        .for_each_ordered(|_, row| assert_eq!(row.value, next.next().unwrap().value))
        .unwrap();
    assert!(next.next().is_none());
    assert_eq!(stats.general_rows, 0);
    let stats = parser
        .rows::<Row>("row", &text)
        .par_for_each(|_, _| {})
        .unwrap();
    assert_eq!(stats.general_rows, 0);
    assert_eq!(stats.rows as usize, reference.row.len());

    let source = "[[row]]\nvalue = 'a\\b'\n[[row]]\nvalue = \"a\\tb\"\n";
    let mut got = Vec::new();
    parser
        .rows::<Mixed>("row", source)
        .for_each_ordered(|_, row| got.push(row.value))
        .unwrap();
    assert!(matches!(got[0], Cow::Borrowed("a\\b")));
    assert!(matches!(&got[1], Cow::Owned(s) if s == "a\tb"));
}

#[test]
fn invalid_escape_stops_in_the_failing_row_before_delivery() {
    for escape in [
        r"\0",
        r"\a",
        r"\v",
        r"\/",
        r"\x",
        r"\x2",
        r"\x+f",
        r"\u12",
        r"\ugggg",
        r"\ud800",
        r"\uDFFF",
        r"\U00110000",
        r"\UFFFFFFFF",
        r"\uD834\uDD1E",
        "\\雪",
        "\\",
        "\\ \tx",
        "\x7f",
        "\x01",
        "\r",
    ] {
        for quotes in ["\"", "\"\"\""] {
            let base = "[[row]]\nvalue = \"雪\\u00e9\"\n";
            let input = format!(
                "{}[[row]]\nvalue = {quotes}a{escape}{quotes}\n{base}",
                base.repeat(13)
            );
            let expected = toml::from_str::<Strings>(&input).unwrap_err();
            let parser = Parser::default().block_bytes(64);
            let actual = parser.parse_str::<Strings>(&input).unwrap_err();
            let inline = format!(
                "values=[{{value='ok'}},{{value={quotes}a{escape}{quotes}}},{{value='late'}}]"
            );
            assert!(toml::from_str::<Inline>(&inline).is_err());
            assert!(parser.parse_str::<Inline>(&inline).is_err());
            assert!(
                parser
                    .inline_rows::<Row>("values", &inline)
                    .count()
                    .is_err()
            );
            let mut delivered = 0;
            let result = parser
                .inline_stream::<Row>("values", inline.as_bytes())
                .batch_bytes(32)
                .for_each_ordered(|_, row| {
                    assert_eq!(row.value, "ok");
                    delivered += 1;
                });
            assert!(result.is_err());
            assert_eq!(delivered, 1);
            let start = 13 * base.len();
            let bad_row = start..input.len() - base.len();
            assert!(expected.span().unwrap().start >= start);
            assert!(
                bad_row.contains(&actual.span().unwrap().start),
                "{escape:?}"
            );
            let mut seen = 0;
            let error = parser
                .stream::<Row>("row", input.as_bytes())
                .batch_bytes(111)
                .for_each_ordered(|_, row| {
                    assert_eq!(row.value, "雪é");
                    seen += 1;
                })
                .unwrap_err();
            let shiori_parse::RowsError::Toml { offset, .. } = error else {
                panic!("{error}")
            };
            assert_eq!(seen, 13);
            assert!(bad_row.contains(&(offset as usize)), "{escape:?}");
        }
    }
}

#[test]
fn borrowed_multiline_values_match_serde() {
    #[derive(Debug, Deserialize, TomlRow)]
    struct Ref<'a> {
        value: &'a str,
    }
    for raw in [
        "\"\"\"abc\r\ndef\"\"\"",
        "\"\"\"\nabc\ndef\"\"\"",
        "\"\"\"\r\nabc\"\"\"",
        "\"\"\"\n\\\n  abc\"\"\"",
        "\"\"\"a\\\n  b\"\"\"",
        "\"\"\"a\\\n  \"\"\"",
        "\"\"\"a\\tb\"\"\"",
        "'''\na\r\nb'''",
        "'a\\tb'",
        "\"a\\tb\"",
    ] {
        let field = format!("value = {raw}\n");
        let text = format!("[[row]]\n{field}");
        let mut got = None;
        let result = Parser::default()
            .rows::<Ref>("row", &text)
            .for_each_ordered(|_, row| got = Some(row.value));
        let want = toml::from_str::<Ref>(&field);
        assert_eq!(result.is_ok(), want.is_ok(), "{raw:?} {result:?} {want:?}");
        assert_eq!(got, want.ok().map(|r| r.value));
    }
}

#[test]
fn quoted_keys_and_array_commas_keep_the_direct_path() {
    let source = r#"[[row]]
"va\u006cue" = "\e\xAf\n"
[[row]]
'value' = '''
\not an escape'''
"#;
    let parser = Parser::default().block_bytes(4);
    let (typed, stats) = parser.parse_str::<Strings>(source).unwrap();
    assert_eq!(typed, toml::from_str::<Strings>(source).unwrap());
    assert_eq!(stats.path, shiori_parse::Path::Direct);
    let stats = parser
        .rows::<Row>("row", source)
        .for_each_ordered(|_, _| {})
        .unwrap();
    assert_eq!(stats.general_rows, 0);
    for invalid in [r#""val\que""#, r#""""value""""#, r#""\uD800""#] {
        let text = format!("[[row]]\n{invalid} = 'x'\n");
        assert!(parser.rows::<Row>("row", &text).count().is_err());
    }
    let duplicate = "[[row]]\nvalue='a'\n\"val\\u0075e\"='b'\n";
    assert!(parser.rows::<Row>("row", duplicate).count().is_err());

    #[derive(Debug, Deserialize, TomlDecode, PartialEq)]
    struct List {
        #[parallel(array)]
        values: Vec<String>,
    }
    let item = r#""a\\\",b,\u96ea", 'a,\no', """a, "fake" , b\\
""","#;
    let text = format!("values = [{}]\n", item.repeat(100));
    let expected = toml::from_str::<List>(&text).unwrap();
    for size in [1, 7, 37, 64, 256, 4096] {
        let (actual, stats) = Parser::default()
            .block_bytes(size)
            .parse_str::<List>(&text)
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(stats.path, shiori_parse::Path::Direct, "size {size}");
    }
}
