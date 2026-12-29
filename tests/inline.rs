use serde::Deserialize;
use shiori_parse::{Parser, Path, RowsError, TomlDecode, TomlRow};
use std::borrow::Cow;
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

const KEY: &str = "Rule.rules";

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Doc<'a> {
    #[serde(default)]
    title: &'a str,
    #[serde(rename = "Rule", borrow)]
    #[parallel(section)]
    rule: Section<'a>,
}

#[derive(Debug, Deserialize, TomlDecode, PartialEq)]
struct Section<'a> {
    #[serde(default)]
    version: u16,
    #[serde(borrow)]
    #[parallel(inline)]
    rules: Vec<Rule<'a>>,
}

#[derive(Debug, Deserialize, TomlRow, PartialEq)]
#[serde(deny_unknown_fields)]
struct Rule<'a> {
    id: u32,
    #[serde(borrow)]
    text: Cow<'a, str>,
    #[serde(default)]
    ports: Vec<u16>,
    weight: Option<i16>,
}

fn fixture() -> String {
    use std::fmt::Write;
    let mut s = "title = '''\n[Rule]\nrules = [{ id=0, text='fake' }]\n'''\r\n\
                 [Other]\nrules = []\n[Rule] # ]\r\nversion=7\nrules = [\n"
        .to_owned();
    for i in 0..96 {
        let row = match i % 5 {
            0 => r#"text = 'plain', ports = [1,2], weight = -9"#,
            1 => r#"text = "a\\\"b}, {#]\u96EA\U0001f34e\t\e\x00", ports = []"#,
            2 => "text = '''\r\n}, { id=42, text=\"fake\" } # [\n''''',\nports=[3, # } ,\n5,],",
            3 => "text = \"\"\"\n雪\\\r\n  # \\\\x12\\\"\"\"\\\" }, { \"\"\", weight = 7",
            _ => "# { # }\r\n\"\\u0074ext\"='x', 'weight' = 0,",
        };
        write!(s, "{{ id = {i}, {row} }},").unwrap();
        if i % 6 == 1 {
            s.push_str(" # }, {{ ], \r\n");
        }
    }
    s.push_str("] # ]\r\n");
    s
}

struct SmallReads<'a>(&'a [u8], usize);

impl Read for SmallReads<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.1 += 1;
        if self.1.is_multiple_of(9) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let len = buf.len().min(1 + self.1 % 13);
        self.0.read(&mut buf[..len])
    }
}

#[test]
fn same_rows_and_metadata_across_cuts_and_windows() {
    let text = fixture();
    let expected = toml::from_str::<Doc>(&text).unwrap();
    assert_eq!(expected.rule.rules.len(), 96);
    for threads in [1, 4] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                for block in [1, 7, 16, 29, 64, 127, 256, 4096, 65536] {
                    let parser = Parser::default().block_bytes(block);
                    let (doc, stats) = parser.parse_slice::<Doc>(text.as_bytes()).unwrap();
                    assert_eq!(doc, expected);
                    assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
                    assert!(matches!(doc.rule.rules[0].text, Cow::Borrowed("plain")));
                    assert!(matches!(doc.rule.rules[1].text, Cow::Owned(_)));
                    let mut rows = vec![];
                    let stats = parser
                        .inline_rows::<Rule>(KEY, &text)
                        .for_each_ordered(|_, row| rows.push(row))
                        .unwrap();
                    assert_eq!(rows, expected.rule.rules);
                    assert_eq!(stats.general_rows, 0);
                    if threads > 1 && block <= 256 {
                        assert!(stats.blocks > 1);
                    }
                    for batch in [179, 193, 237, 512] {
                        let mut iter = expected.rule.rules.iter();
                        let stats = parser
                            .inline_stream::<Rule>(KEY, SmallReads(text.as_bytes(), 0))
                            .batch_bytes(batch)
                            .for_each_ordered(|_, row| assert_eq!(&row, iter.next().unwrap()))
                            .unwrap_or_else(|e| {
                                panic!("block={block}, batch={batch}, threads={threads}: {e}")
                            });
                        assert!(iter.next().is_none());
                        assert!(stats.batches > 1);
                        assert_eq!((stats.general_rows, stats.rows), (0, 96));
                    }
                }
            });
    }
}

#[test]
fn dense_one_line_array_order_parallelism_and_early_stop() {
    let records = (0..1000)
        .map(|id| format!(r#"{{text=" }} , {{ \u96ea ",id={id}}}"#))
        .collect::<Vec<_>>();
    let text = format!("[Rule]\nrules=[{}]", records.join(","));
    let parser = Parser::default().block_bytes(128);
    let seen: Vec<_> = (0..1000).map(|_| AtomicUsize::new(0)).collect();
    let stats = parser
        .inline_rows::<Rule>(KEY, &text)
        .par_for_each(|_, row| {
            assert_eq!(row.text, " } , { 雪 ");
            seen[row.id as usize].fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
    assert_eq!((stats.general_rows, stats.rows), (0, 1000));
    assert!(seen.iter().all(|n| n.load(Ordering::Relaxed) == 1));
    let ids = parser
        .inline_stream::<Rule>(KEY, text.as_bytes())
        .batch_bytes(250)
        .filter(|r| r.id % 7 == 0)
        .map(|r| r.id)
        .fold(Vec::new, |ids, _, id| ids.push(id))
        .reduce(|mut a, b| {
            a.extend(b);
            a
        })
        .unwrap();
    assert_eq!(ids, (0..1000).step_by(7).collect::<Vec<_>>());

    let mut calls = 0;
    let result = parser
        .inline_stream::<Rule>(KEY, text.as_bytes())
        .batch_bytes(300)
        .try_for_each_ordered(|_, row| {
            assert_eq!(row.id, calls);
            calls += 1;
            if calls == 13 {
                return Err(io::Error::other("stop").into());
            }
            Ok(())
        });
    assert!(matches!(result, Err(RowsError::Consumer(_))));
    assert_eq!(calls, 13);
}

#[test]
fn malformed_inline_arrays_never_report_success() {
    let row = "{id=1,text='ok'}";
    for bad in [
        ",",
        ",{id=1,text='ok'}",
        "{id=1,text='ok'},,",
        "{id=1,text='ok'} {}",
        "{id=1,id=2,text='ok'}",
        "{id=1,'id'=2,text='ok'}",
        "{id=1 text='ok'}",
        "{id=+01,text='ok'}",
        "{id=-1,text='ok'}",
        "{id=1,text='ok',extra=2}",
        "{id=1,text='ok',ports=[80,,443]}",
        "{id=1,text='ok',ports=[80,443}",
        "{id=1,text='ok' # }",
        "{id=1,text='ok',,}",
        "{id=1,text='\0'}",
        "{text='ok'}",
        r#"{id=1,text="bad\q"}"#,
        r#"{id=1,text="\uD800"}"#,
        r#"{id=1,text="\U00110000"}"#,
        r#"{id=1,text="\xg0"}"#,
        r#"{id=1,text="unclosed}"#,
        "{id=1,text='''never closed}",
    ] {
        let text = format!("[Rule]\nrules=[{row},{bad},{row}]\n");
        rejects(text.as_bytes());
    }
    for text in [
        "[Rule]\nrules=[",
        "[Rule]\nrules=[{}]",
        "[Rule]\nrules=[]]",
        "[Rule]\nrules=[] garbage",
        "[Rule]\nrules=[]\nrules=[]",
        "[Rule]\n'rules'=[]\nrules=[]",
        "[Rule]\n[Rule]\nrules=[]",
        "[Rule]\nrules=[{id=1,text='ok'}, # ]",
        "[Rule]\nrules=[]\r",
        "[Rule]\nrules=[]\n[Rule]\n",
        "[Rule]\nrules=[] # \u{7f}",
    ] {
        rejects(text.as_bytes());
    }
    rejects(b"[Rule]\nrules=[{id=1,text='\xff'}]");
    rejects(b"[Rule]\nrules=[{id=1,text='ok'}] # \xff");
}

fn rejects(bytes: &[u8]) {
    assert!(toml::from_slice::<Doc>(bytes).is_err(), "{bytes:?}");
    for block in [1, 13, 4096] {
        let parser = Parser::default().block_bytes(block);
        let text = String::from_utf8_lossy(bytes);
        assert!(
            parser.parse_slice::<Doc>(bytes).is_err(),
            "typed {block} {text:?}"
        );
        assert!(
            parser.inline_rows::<Rule>(KEY, bytes).count().is_err(),
            "memory {block} {text:?}"
        );
        for batch in [48, bytes.len().max(1), 1024] {
            assert!(
                parser
                    .inline_stream::<Rule>(KEY, bytes)
                    .batch_bytes(batch)
                    .count()
                    .is_err(),
                "stream {block} {batch} {text:?}"
            );
        }
    }
}

// A zero counter alone can't prove that no retry ran on the error path.
// Empty placeholders are fine, deserializing even one real row is not.
#[test]
fn no_implicit_serde_retry_on_valid_or_broken_input() {
    #[derive(Debug, TomlRow)]
    struct DirectOnly {
        id: u64,
    }
    impl<'de> Deserialize<'de> for DirectOnly {
        fn deserialize<D: serde::Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
            panic!("a row reached the general deserializer");
        }
    }
    #[derive(Debug, Deserialize, TomlDecode)]
    struct Inner {
        #[parallel(inline)]
        rules: shiori_parse::Chunks<DirectOnly>,
    }
    #[derive(Debug, Deserialize, TomlDecode)]
    struct Outer {
        #[serde(rename = "Rule")]
        #[parallel(section)]
        section: Inner,
    }
    let parser = Parser::default().block_bytes(29);
    for suffix in ["", ",", ",{id='not a number'}", ",{id=1,id=2}", ",,"] {
        let text = format!("[Rule]\nrules=[{}{{id=1}}{suffix}]", "{id=1},".repeat(180));
        let valid = suffix.len() <= 1;
        let result = parser.parse_str::<Outer>(&text);
        assert_eq!(result.is_ok(), valid);
        if let Ok((doc, stats)) = result {
            assert_eq!(stats.path, Path::Direct);
            assert!(doc.section.rules.as_chunks().len() > 1);
            assert_eq!(doc.section.rules.iter().map(|r| r.id).sum::<u64>(), 181);
        }
        let mut count = 0;
        let result = parser
            .inline_rows::<DirectOnly>(KEY, &text)
            .for_each_ordered(|_, row| count += row.id);
        assert_eq!(result.is_ok(), valid);
        assert!(count <= 181);
        let result = parser
            .inline_stream::<DirectOnly>(KEY, text.as_bytes())
            .batch_bytes(79)
            .count();
        assert_eq!(result.is_ok(), valid);
        if valid {
            assert_eq!(result.unwrap(), 181);
        }
    }
}

#[test]
fn array_body_single_byte_mutations_match_toml() {
    let head = b"[Rule]\nrules=[";
    let body = br#"{id=1,text="a\"}, {b",ports=[2,3]}, {id=20,text='x'},"#;
    let mut data = [head.as_slice(), body, b"]\n"].concat();
    let parser = Parser::default().block_bytes(14);
    for (i, &original) in body.iter().enumerate() {
        for &b in b"\0\t\n\r \"'#,.0=AB[]{}\\_\x7f\xff" {
            data[head.len() + i] = b;
            let expected = toml::from_slice::<Doc>(&data).ok();
            let got = parser.parse_slice::<Doc>(&data).ok().map(|(doc, _)| doc);
            let input = String::from_utf8_lossy(&data);
            assert_eq!(expected, got, "typed {input:?}");
            let count = expected.map(|d| d.rule.rules.len() as u64);
            let got = parser.inline_rows::<Rule>(KEY, &data).count().ok();
            assert_eq!(count, got, "memory {input:?}");
            let got = parser
                .inline_stream::<Rule>(KEY, data.as_slice())
                .batch_bytes(49)
                .count()
                .ok();
            assert_eq!(count, got, "stream {input:?}");
        }
        data[head.len() + i] = original;
    }
}

#[test]
fn scalar_spellings_in_the_same_record_stay_direct() {
    #[derive(Debug, Deserialize, TomlRow, PartialEq)]
    struct Scalars {
        bytes: u64,
        ports: [u16; 3],
        score: f64,
        ratio: f32,
        when: shiori_parse::Datetime,
    }
    #[derive(Debug, Deserialize, PartialEq, TomlDecode)]
    struct Batch {
        #[parallel(inline)]
        rules: Vec<Scalars>,
    }
    #[derive(Debug, Deserialize, PartialEq, TomlDecode)]
    struct Root {
        #[serde(rename = "Rule")]
        #[parallel(section)]
        section: Batch,
    }
    let source = "[Rule]\nrules=[\
        {bytes=0xFF_FF,ports=[80,0o10,0b10_00],score=+1.25e-3,ratio=1_0.0,when=1979-05-27T07:32:00Z},\
        {bytes=18_446_744_073_709_551_615,ports=[1,2,3],score=1,ratio=-inf,when=2000-02-29 12:34:56.123+01:00},\
        {bytes=0,ports=[0,0,0],score=-0.0,ratio=+1e2,when=08:09}]";
    let want = toml::from_str::<Root>(source).unwrap();
    let parser = Parser::default().block_bytes(13);
    let (got, stats) = parser.parse_str::<Root>(source).unwrap();
    assert_eq!(got, want);
    assert_eq!((stats.path, stats.general_blocks), (Path::Direct, 0));
    let mut rows = vec![];
    let stats = parser
        .inline_stream::<Scalars>(KEY, source.as_bytes())
        .batch_bytes(144)
        .for_each_ordered(|_, row| rows.push(row))
        .unwrap();
    assert_eq!(rows, want.section.rules);
    assert_eq!(stats.general_rows, 0);
}
