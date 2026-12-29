//! Deliveries, not only results: which rows reach a callback, how often and
//! in which order, for every window and block size around the hard cases.
use serde::Deserialize;
use shiori_parse::rows::BoxError;
use shiori_parse::{Parser, RowStats, RowsError, TomlRow};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone, PartialEq, PartialOrd, Deserialize, TomlRow)]
struct Row {
    s: String,
    #[serde(default)]
    n: Vec<i64>,
}

#[derive(Debug, Deserialize, TomlRow)]
struct Text<'a> {
    s: &'a str,
}

/// Return at most a few bytes per call, like a pipe.
struct Trickle<'a>(&'a [u8], usize);

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.1 = self.1 * 7 % 61 + 1;
        if self.1 == 5 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = buf.len().min(self.1);
        self.0.read(&mut buf[..n])
    }
}

fn pool(threads: usize, run: impl FnOnce() + Send) {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap()
        .install(run);
}

fn reference(text: &str) -> Result<Vec<Row>, toml::de::Error> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        r: Vec<Row>,
    }
    toml::from_str::<Doc>(text).map(|doc| doc.r)
}

/// Everything one operation delivered, and how it ended.
type Outcome = (Vec<Row>, Result<RowStats, RowsError>);

macro_rules! outcomes {
    ($rows:expr) => {{
        let mut ordered = Vec::new();
        let result = $rows.for_each_ordered(|_, row| ordered.push(row));
        let parallel = Mutex::new(Vec::new());
        let unordered = $rows.par_for_each(|_, row| parallel.lock().unwrap().push(row));
        let folded = $rows
            .fold(Vec::new, |rows, _, row| rows.push(row))
            .reduce(|mut a, b| {
                a.extend(b);
                a
            });
        let out: [Outcome; 2] = [
            (ordered, result),
            (parallel.into_inner().unwrap(), unordered),
        ];
        (out, folded)
    }};
}

fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a, b| a.partial_cmp(b).unwrap());
    rows
}

/// Compare with the general parser. `batches` lists window sizes that must
/// succeed or fail exactly like the whole document.
fn compare(text: &str, blocks: Range<usize>, batches: Range<usize>) {
    let expected = reference(text);
    let check = |label: String, ([ordered, unordered], folded): ([Outcome; 2], _)| {
        let folded: Result<Vec<Row>, RowsError> = folded;
        match &expected {
            Ok(rows) => {
                assert_eq!(ordered.1.unwrap().rows, rows.len() as u64, "{label}");
                assert_eq!(&ordered.0, rows, "{label}");
                assert_eq!(unordered.1.unwrap().rows, rows.len() as u64, "{label}");
                assert_eq!(sorted(unordered.0), sorted(rows.clone()), "{label}");
                assert_eq!(&folded.unwrap(), rows, "{label}");
            }
            Err(error) => {
                for result in [ordered.1, unordered.1] {
                    let RowsError::Toml { offset, .. } = result.unwrap_err() else {
                        panic!("{label}: wrong kind of error");
                    };
                    // Missing fields have no position inside the row.
                    let start = error.span().map_or(0, |span| span.start);
                    if text.contains("[1,\n[[r]]") {
                        // A header ends the row here, but the general parser
                        // continues the unclosed array for a few bytes.
                        assert!(offset <= start as u64 && start as u64 - offset < 10);
                        continue;
                    }
                    assert_eq!(offset, start as u64, "{label}: {text}");
                }
                assert!(folded.is_err(), "{label}");
            }
        }
    };
    for block in blocks {
        let parser = Parser::default().block_bytes(block);
        check(
            format!("memory, block {block}"),
            outcomes!(parser.rows::<Row>("r", text)),
        );
    }
    for batch in batches {
        check(
            format!("stream, batch {batch}"),
            outcomes!(
                Parser::default()
                    .block_bytes(batch / 5)
                    .stream::<Row>("r", Trickle(text.as_bytes(), batch))
                    .batch_bytes(batch)
            ),
        );
    }
}

const TRICKY: [&str; 12] = [
    "[[r]]\ns = 'a'\n",
    "[[r]]\r\ns = 'a'\r\n",
    "[[r]]\ns = '''\n[[r]]\ns = 'fake'\n'''\n",
    "[[r]]\ns = \"\"\"雪\\\"\"\"\\\"\n[[r]]\ns = 'fake'\n\"\"\"\"\"\n",
    "[[r]]\ns = \"a\\n\\u00e9\"\nn = [1, 2]\n",
    "[[r]] # '''\ns = \"'''\" # \"\"\"\n# [[r]]\n",
    "[[r]]\nn = [\n1, # ]\n2,\n]\ns = ''\n",
    "[[ r ]]\ns = 'spaced header'\n",
    "  [[r]]\ns = 'indented'\n",
    "[[\"r\"]]\ns = 'quoted'\n",
    "[[r]]\n\n# comment\n\ns = 'later'\n\n\n",
    "[[r]]\n\"s\" = 'quoted key'\n",
];

#[test]
fn every_row_arrives_once_for_every_window_and_block_size() {
    // The first header has to be canonical to divide the document.
    let head = "title = '''\n[[r]]\ns = 'metadata'\n'''\n[[r]]\ns = 'first'\n";
    let mut text = head.to_owned();
    let mut seed = 7u64;
    for _ in 0..40 {
        seed = seed * 1103515245 % 2147483647 + 12345;
        // An uncommon header is not a place to split. Follow it with a
        // canonical one so that every pair fits in the smallest window.
        text.push_str(TRICKY[seed as usize / 64 % TRICKY.len()]);
        text.push_str(TRICKY[seed as usize / 4096 % 7]);
    }
    for threads in [1, 4] {
        pool(threads, || compare(&text, 1..260, 150..400));
    }
    for (i, row) in TRICKY.iter().enumerate() {
        for next in TRICKY.iter().skip(i % 3).step_by(3) {
            let text = format!("[[r]]\ns = 'x'\n{row}{next}{row}");
            pool(3, || compare(&text, 1..40, 170..180));
        }
    }
}

#[test]
fn names_that_are_values_can_occur_in_nested_arrays() {
    #[derive(Debug, PartialEq, Deserialize, TomlRow)]
    #[parallel(serde)]
    struct Nested {
        x: toml::Value,
    }
    for name in ["1", "true", "nan", "1979-05-27", "0xff", "inf"] {
        let row = format!("[[{name}]]\nx = [\n[[{name}]]\n, [\n[[{name}]]\n]]\n");
        let text = format!("y = [\n[[{name}]]\n]\n{}", row.repeat(30));
        for block in (1..80).chain([10_000]) {
            let parser = Parser::default().block_bytes(block);
            let count = AtomicUsize::new(0);
            let check = |_, row: Nested| {
                let x = row.x.as_array().unwrap();
                assert_eq!(x.len(), 2);
                count.fetch_add(1, Ordering::Relaxed);
            };
            let whole = parser.rows::<Nested>(name, &text).par_for_each(check);
            assert_eq!(whole.unwrap().rows, 30);
            parser
                .stream::<Nested>(name, text.as_bytes())
                .batch_bytes(row.len() * 2 + 40)
                .for_each_ordered(check)
                .unwrap();
            assert_eq!(count.load(Ordering::Relaxed), 60);
        }
    }
}

#[test]
fn an_ordered_consumer_sees_exactly_the_rows_before_an_error() {
    let good = "[[r]]\ns = 'abc'\n";
    for bad in [
        "[[r]]\ns = 'open\n",
        "[[r]]\ns = 5\n",
        "[[r]]\ns = 'a'\ns = 'b'\n",
        "[[r]]\ns = 'a'\nn = [1,\n",
        "[[r]]\ns = '\u{1}'\n",
        "[[r]]\ns = 'a' b\n",
        "[[r]]x\ns = 'a'\n",
        "[[r]]\ns = 'a'\n]\n",
    ] {
        for before in [0, 1, 17, 40] {
            let text = format!("{}{bad}{}", good.repeat(before), good.repeat(23));
            compare(&text, 1..70, 0..0);
            let want = reference(&text).unwrap_err().span().unwrap().start as u64;
            for block in (1..90).chain([4096]) {
                let mut seen = 0;
                let result = Parser::default()
                    .block_bytes(block)
                    .stream::<Row>("r", text.as_bytes())
                    .batch_bytes(200)
                    .for_each_ordered(|_, _| seen += 1);
                // An unclosed array can only be recognized as too long.
                match result.unwrap_err() {
                    RowsError::Toml { .. } if bad.contains("[1,") => {}
                    RowsError::Toml { offset, .. } => assert_eq!(offset, want, "{bad}"),
                    RowsError::Layout { .. } => assert!(bad.contains("[1,"), "{bad}"),
                    other => panic!("{other:?}"),
                }
                assert_eq!(seen, before, "block {block}, {bad}");
            }
        }
    }
    let mut bytes = good.repeat(30).into_bytes();
    let at = good.len() * 20 + 11;
    bytes[at] = 0xff;
    for block in 1..200 {
        let mut seen = 0;
        let result = Parser::default()
            .block_bytes(block)
            .rows::<Row>("r", &bytes)
            .for_each_ordered(|_, _| seen += 1);
        let error = result.unwrap_err();
        assert!(matches!(error, RowsError::Toml { offset, .. } if offset == at as u64));
        assert_eq!(seen, 20);
    }
}

#[test]
fn unsigned_limits_and_signed_zero_match_serde() {
    #[derive(Debug, Deserialize, TomlRow)]
    struct Number {
        x: u64,
    }
    #[derive(Deserialize)]
    struct Doc {
        r: Vec<Number>,
    }
    let parser = Parser::default().block_bytes(16);
    for literal in [
        "-1",
        "-0",
        "+0",
        "000",
        "9223372036854775807",
        "9223372036854775808",
        "18446744073709551615",
        "+18446744073709551615",
        "18446744073709551616",
    ] {
        let text = format!("[[r]]\nx = 3\n[[r]]\nx = {literal}\n[[r]]\nx = 5\n");
        let expected = toml::from_str::<Doc>(&text)
            .map(|doc| doc.r.into_iter().map(|n| n.x).collect::<Vec<_>>())
            .ok();
        let mut got = Vec::new();
        let result = parser
            .stream::<Number>("r", text.as_bytes())
            .batch_bytes(36)
            .for_each_ordered(|_, row| got.push(row.x));
        assert_eq!(result.map(|_| got).ok(), expected, "{literal}");
    }
}

#[test]
fn callback_errors_stop_an_ordered_consumer_and_keep_their_type() {
    let text = "[[r]]\ns = 'abc'\n".repeat(400);
    let mut seen = 0;
    let error = Parser::default()
        .block_bytes(64)
        .rows::<Text>("r", &text)
        .map(|row| row.s.len())
        .try_for_each_ordered(|_, n| {
            seen += n;
            if seen == 300 {
                Err(io::Error::new(io::ErrorKind::StorageFull, "full"))?;
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(seen, 300);
    assert_eq!(error.to_string(), "full");
    let source = std::error::Error::source(&error).unwrap();
    assert_eq!(
        source.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::StorageFull
    );
    let RowsError::Consumer(inner) = error else {
        panic!("wrong kind");
    };
    let inner = inner.downcast::<io::Error>().unwrap();
    assert_eq!(inner.kind(), io::ErrorKind::StorageFull);

    let calls = AtomicUsize::new(0);
    let error = Parser::default()
        .block_bytes(64)
        .rows::<Text>("r", &text)
        .try_par_for_each(|_, _| -> Result<(), BoxError> {
            calls.fetch_add(1, Ordering::Relaxed);
            Err("stop".into())
        })
        .unwrap_err();
    assert_eq!(io::Error::from(error).to_string(), "stop");
    // One failed row per task that had already started.
    assert!(calls.load(Ordering::Relaxed) < 100);
    let result = Parser::default()
        .stream::<Text>("r", text.as_bytes())
        .batch_bytes(100)
        .try_fold(|| 0, |_, _, _| Err("stop".into()))
        .reduce(|a: i32, b| a + b);
    assert!(matches!(result, Err(RowsError::Consumer(_))));
}

#[test]
fn panics_in_any_step_reach_the_caller() {
    let text = "[[r]]\ns = 'abc'\n".repeat(400);
    let caught = |run: &(dyn Fn() + Sync)| {
        for threads in [1, 2, 4] {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pool(threads, run);
            }));
            assert!(result.is_err());
        }
    };
    let parser = Parser::default().block_bytes(64);
    let rows = || parser.rows::<Text>("r", &text);
    let n = AtomicUsize::new(0);
    let fail = |at| {
        let n = n.fetch_add(1, Ordering::Relaxed);
        assert!(n % 400 != at);
    };
    caught(&|| drop(rows().map(|_| fail(399)).for_each_ordered(|_, _| ())));
    n.store(0, Ordering::Relaxed);
    caught(&|| drop(rows().for_each_ordered(|_, _| fail(200))));
    n.store(0, Ordering::Relaxed);
    caught(&|| drop(rows().par_for_each(|_, _| fail(200))));
}

/// Tracks how much input is requested before rows are consumed.
struct Metered<'a> {
    input: &'a [u8],
    read: &'a AtomicUsize,
}

impl Read for Metered<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        self.read.fetch_add(n, Ordering::Relaxed);
        Ok(n)
    }
}

#[test]
fn streams_stay_within_two_windows_and_report_batch_offsets() {
    let row = "[[r]]\ns = 'abcdefgh'\n";
    let head = "title = 'x'\n";
    let text = format!("{head}{}", row.repeat(5000));
    let batch = 1000;
    let read = AtomicUsize::new(0);
    let input = Metered {
        input: text.as_bytes(),
        read: &read,
    };
    let mut offsets: Vec<u64> = Vec::new();
    let mut rows = 0;
    let stats = Parser::default()
        .stream::<Text>("r", input)
        .batch_bytes(batch)
        .for_each_ordered(|ctx, item| {
            assert_eq!(item.s, "abcdefgh");
            let at = head.len() + rows * row.len();
            assert!(read.load(Ordering::Relaxed) <= at + 2 * batch + 2 * row.len());
            rows += 1;
            if offsets.last() != Some(&ctx.batch_offset) {
                offsets.push(ctx.batch_offset);
            }
        })
        .unwrap();
    assert_eq!((rows, stats.rows, stats.general_rows), (5000, 5000, 0));
    assert_eq!(offsets.len() as u64, stats.batches);
    assert_eq!(offsets[0], 0);
    for at in &offsets[1..] {
        assert!(text[*at as usize..].starts_with(row));
    }
    let mut offset = None;
    Parser::default()
        .block_bytes(500)
        .rows::<Text>("r", &text)
        .for_each_ordered(|ctx, _| offset = Some(ctx.batch_offset))
        .unwrap();
    assert_eq!(offset, Some(0));
}

#[test]
fn oversized_rows_and_foreign_tables_are_errors_not_missing_rows() {
    let row = "[[r]]\ns = 'x'\n";
    let long = format!("[[r]]\ns = 'y'\n{}", "# note\n".repeat(200));
    for text in [
        format!("{}{long}", row.repeat(50)),
        format!("{}{long}{row}", row.repeat(50)),
        format!("{}[[r]]\ns = '{}'\n", row.repeat(50), "z".repeat(1500)),
    ] {
        let mut seen = 0;
        let error = Parser::default()
            .stream::<Text>("r", text.as_bytes())
            .batch_bytes(300)
            .for_each_ordered(|_, _| seen += 1)
            .unwrap_err();
        assert_eq!(seen, 50);
        let at = (row.len() * 50) as u64;
        assert!(matches!(error, RowsError::Layout { offset, .. } if offset == at));
        // Enough space, or no window at all, accepts the same input.
        let count = Parser::default()
            .stream::<Text>("r", text.as_bytes())
            .batch_bytes(text.len())
            .count();
        assert_eq!(count.unwrap(), reference(&text).unwrap().len() as u64);
    }
    for other in ["[other]\nx = 1\n", "[[other]]\nx = 1\n"] {
        let text = format!("{}{other}{}", row.repeat(20), row.repeat(3));
        for block in 1..60 {
            let parser = Parser::default().block_bytes(block);
            for error in [
                parser.rows::<Text>("r", &text).count().unwrap_err(),
                parser
                    .stream::<Text>("r", text.as_bytes())
                    .batch_bytes(64)
                    .count()
                    .unwrap_err(),
            ] {
                assert!(matches!(error, RowsError::Layout { .. }), "{error}");
            }
        }
    }
    let far = format!("{}{row}", "# header out of reach\n".repeat(20));
    let error = Parser::default()
        .stream::<Text>("r", far.as_bytes())
        .batch_bytes(100)
        .count()
        .unwrap_err();
    assert!(matches!(error, RowsError::Layout { offset: 0, .. }));
}

#[test]
fn unusual_documents_in_memory_use_the_full_grammar_before_any_callback() {
    for (text, want) in [
        ("", vec![]),
        ("# nothing\nx = 1", vec![]),
        ("r = [{ s = 'a' }, { s = 'b' }]", vec!["a", "b"]),
        (
            "[[ r ]]\ns = 'a'\n[[r]]\ns = 'b'\n[other]\nx = 1",
            vec!["a", "b"],
        ),
        ("[['r']]\ns = 'a'\n[['r']]\ns = 'b'", vec!["a", "b"]),
        ("\u{feff}[[r]]\ns = 'a'", vec!["a"]),
        (
            "\u{feff}# x\n[[r]]\ns = 'a'\n[[r]]\ns = 'b' # end",
            vec!["a", "b"],
        ),
    ] {
        let mut seen = Vec::new();
        let parser = Parser::default();
        parser
            .rows::<Text>("r", text)
            .for_each_ordered(|_, row| seen.push(row.s))
            .unwrap();
        assert_eq!(seen, want, "{text}");
        let mut seen = Vec::new();
        parser
            .stream::<Text>("r", text.as_bytes())
            .for_each_ordered(|_, row| seen.push(row.s.to_owned()))
            .unwrap();
        assert_eq!(seen, want, "{text}");
    }
    for bad in [
        "r = 1",
        "[r]\ns = 'a'",
        "x = 1\nx = 2\n[[r]]\ns = 'a'",
        "x = '''\n[[r]]\ns = 'a'",
        "r = []\n[[r]]\ns = 'a'",
        "r.x = 1\n[[r]]\ns = 'a'",
    ] {
        for result in [
            Parser::default()
                .rows::<Text>("r", bad)
                .for_each_ordered(|_, _| panic!("{bad}")),
            Parser::default()
                .stream::<Text>("r", bad.as_bytes())
                .par_for_each(|_, _| panic!("{bad}")),
        ] {
            assert!(result.is_err(), "{bad}");
        }
    }
    for name in ["", "a.b", "'a'", "a b"] {
        assert!(Parser::default().rows::<Text>(name, "").count().is_err());
    }
}

#[test]
fn metadata_is_decoded_first_and_does_not_consume_rows() {
    #[derive(Debug, PartialEq, Deserialize)]
    struct Meta<T> {
        title: T,
        #[serde(default)]
        limit: Option<usize>,
    }
    let text = format!(
        "title = '''[[r]]'''\nlimit = 3\n{}",
        "[[r]]\ns = 'abc'\n".repeat(100)
    );
    let parser = Parser::default().block_bytes(100);
    let (meta, rows) = parser
        .rows::<Text>("r", &text)
        .metadata::<Meta<&str>>()
        .unwrap();
    assert_eq!((meta.title, meta.limit), ("[[r]]", Some(3)));
    let limit = meta.limit.unwrap();
    assert_eq!(
        rows.filter(|row| row.s.len() == limit).count().unwrap(),
        100
    );

    // The pipeline can be built in steps and does not borrow the parser.
    let rows = Parser::default().stream::<Text>("r", text.as_bytes());
    let (meta, rows) = rows.batch_bytes(80).metadata::<Meta<String>>().unwrap();
    let hits = AtomicUsize::new(0);
    rows.par_for_each(|_, row| {
        hits.fetch_add(
            usize::from(row.s.len() == meta.limit.unwrap()),
            Ordering::Relaxed,
        );
    })
    .unwrap();
    assert_eq!(hits.into_inner(), 100);

    let missing = parser.rows::<Text>("r", "x = 1\n[[r]]\ns = 'a'\n");
    let error = missing.metadata::<Meta<String>>().err().unwrap();
    assert!(error.to_string().contains("title"), "{error}");
}

#[test]
fn accumulators_borrow_from_memory_and_merge_in_source_order() {
    let text: String = (0..3000)
        .map(|i| format!("[[r]]\ns = 'key{}'\n", i % 7))
        .collect();
    let parser = Parser::default().block_bytes(500);
    let counts: BTreeMap<&str, usize> = parser
        .rows::<Text>("r", &text)
        .fold(BTreeMap::new, |map, _, row| {
            *map.entry(row.s).or_default() += 1;
        })
        .reduce(|mut a, b| {
            for (key, n) in b {
                *a.entry(key).or_default() += n;
            }
            a
        })
        .unwrap();
    assert_eq!(counts.len(), 7);
    assert_eq!(counts.values().sum::<usize>(), 3000);

    // String concatenation is associative but not commutative.
    let want: String = (0..3000).map(|i| (i % 7).to_string()).collect();
    for batch in [100, 1717, 1 << 20] {
        let joined = parser
            .stream::<Text>("r", text.as_bytes())
            .batch_bytes(batch)
            .map(|row| row.s.as_bytes()[3] as char)
            .fold(String::new, |out, _, digit| out.push(digit))
            .reduce(|a, b| a + &b)
            .unwrap();
        assert_eq!(joined, want);
    }
}

#[test]
fn ordered_consumers_run_on_the_calling_thread_without_send() {
    let text = "[[r]]\ns = 'abc'\n".repeat(2000);
    let me = std::thread::current().id();
    let state = std::rc::Rc::new(std::cell::Cell::new(0));
    let workers = Mutex::new(std::collections::HashSet::new());
    Parser::default()
        .block_bytes(256)
        .rows::<Text>("r", &text)
        .map(|row| {
            workers.lock().unwrap().insert(std::thread::current().id());
            std::thread::yield_now();
            row.s.len()
        })
        .for_each_ordered(|_, n| {
            assert_eq!(std::thread::current().id(), me);
            state.set(state.get() + n);
        })
        .unwrap();
    assert_eq!(state.get(), 6000);
    assert!(!workers.lock().unwrap().is_empty());
}

#[test]
fn serde_rows_keep_nested_tables_and_document_offsets() {
    #[derive(Deserialize)]
    struct Options<'a> {
        mode: &'a str,
    }
    #[derive(Deserialize, TomlRow)]
    #[parallel(serde)]
    #[serde(rename_all = "kebab-case")]
    struct Route<'a> {
        full_name: toml::Spanned<String>,
        #[serde(borrow)]
        options: Options<'a>,
    }
    let row = "[[route]]\nfull-name = 'abc'\n[route.options]\nmode = 'fast'\n";
    let text = format!("x = 1\n{}", row.repeat(200));
    for block in [50, 333, 1 << 20] {
        let mut i = 0;
        let mut check = |route: &Route| {
            let at = 6 + i * row.len() + row.find("'abc'").unwrap();
            assert_eq!(route.full_name.span(), at..at + 5);
            assert_eq!(route.options.mode, "fast");
            i += 1;
        };
        let parser = Parser::default().block_bytes(block);
        let stats = parser
            .rows::<Route>("route", &text)
            .for_each_ordered(|_, route| check(&route))
            .unwrap();
        assert_eq!(stats.general_rows, 200);
        i = 0;
        let mut check = |route: &Route| {
            let at = 6 + i * row.len() + row.find("'abc'").unwrap();
            assert_eq!(route.full_name.span(), at..at + 5);
            i += 1;
        };
        parser
            .stream::<Route>("route", text.as_bytes())
            .batch_bytes(700)
            .for_each_ordered(|_, route| check(&route))
            .unwrap();
        assert_eq!(i, 200);
        let bad = text.replacen("mode = 'fast'\n[[route]]", "mode = 5\n[[route]]", 100);
        let bad = bad.replacen("mode = 5", "mode = 'fast'", 99);
        let error = parser
            .stream::<Route>("route", bad.as_bytes())
            .batch_bytes(700)
            .count()
            .unwrap_err();
        let at = bad.find("mode = 5").unwrap() + 7;
        assert!(matches!(error, RowsError::Toml { offset, .. } if offset == at as u64));
    }
}

#[test]
fn reader_failures_surface_after_the_rows_already_read() {
    struct Broken<'a>(&'a [u8]);
    impl Read for Broken<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.read(buf)? {
                0 => Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset")),
                n => Ok(n),
            }
        }
    }
    let text = "[[r]]\ns = 'abc'\n".repeat(100);
    let mut seen = 0;
    let error = Parser::default()
        .stream::<Text>("r", Broken(text.as_bytes()))
        .batch_bytes(160)
        .for_each_ordered(|_, _| seen += 1)
        .unwrap_err();
    assert_eq!(
        io::Error::from(error).kind(),
        io::ErrorKind::ConnectionReset
    );
    // The final header has no proof of completeness without the end.
    assert_eq!(seen, 99);
}

#[test]
fn editors_feed_streams_and_reject_changed_files() {
    use shiori_edit::{Editor, FULL, STREAM};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    let text = "x = 1\n".to_owned() + &"[[r]]\ns = 'abc'\n".repeat(5000);
    for mode in [STREAM, FULL] {
        std::fs::write(&path, &text).unwrap();
        let input = Editor::open_with_mode(&path, mode).unwrap();
        let rows = Parser::default().stream::<Text>("r", input.reader());
        assert_eq!(rows.batch_bytes(3000).count().unwrap(), 5000);
        if let Some(bytes) = input.as_bytes() {
            let count = Parser::default().rows::<Text>("r", bytes).count();
            assert_eq!(count.unwrap(), 5000);
        }
        std::fs::write(&path, "changed = true").unwrap();
        let rows = Parser::default().stream::<Text>("r", input.reader());
        assert!(matches!(rows.count(), Err(RowsError::Io(_))));
    }
}
