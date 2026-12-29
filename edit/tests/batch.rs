use shiori_edit::{Date, Datetime, Document, Editor, SaveOptions};
use std::{fs, io};
use tempfile::tempdir;
use toml::Table;

#[test]
fn build_then_update_two_dates_without_quoting() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("dates.toml");
    let mut document = Document::create(&path)?;
    assert!(Document::create(&path).is_err());
    document.batch_write(|b| {
        b.section("a")
            .section("b")
            .key("c")
            .value::<Date>("1970-1-1");
        b.section("1")
            .section("2")
            .key("3")
            .value::<Date>("1970-1-1");
    })?;
    let result = fs::read_to_string(&path)?;
    let tree: Table = toml::from_str(&result).unwrap();
    let first = &tree["a"]["b"]["c"];
    assert_eq!(first.as_datetime().unwrap().to_string(), "1970-01-01");
    assert_eq!(first, &tree["1"]["2"]["3"]);
    document.batch_write(|b| {
        b.section("1")
            .section("2")
            .key("3")
            .value::<Date>("2000-2-29");
        b.section("a")
            .section("b")
            .key("c")
            .value::<Date>("2024-12-31");
    })?;
    assert_eq!(
        fs::read_to_string(path)?,
        result
            .replacen("1970-01-01", "2024-12-31", 1)
            .replace("1970-01-01", "2000-02-29")
    );
    Ok(())
}

#[test]
fn preserve_spelling_bom_and_multiline_ranges() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let text = "\u{feff}# head\r\n\"a.b\" . c = 'old' # dot\r\n  [ 'a' . \"\\u0062\" ] # table\r\n\"c\"  =  '''start\r\n[a.b]\r\nc = 3\r\n'''\t# end\r\n[1]\r\n2.3 = 1999-01-01";
    fs::write(&path, text)?;
    let mut doc = Document::open(&path)?;
    doc.batch_write(|b| {
        b.section("a.b").key("c").value::<String>("new \"value\"");
        b.section("a")
            .section("b")
            .key("c")
            .value::<Date>("1970-1-1");
        b.section("1")
            .section("2")
            .key("3")
            .value::<Date>("1980-10-11");
    })?;
    let expected = text
        .replace("'old'", "'new \"value\"'")
        .replace("'''start\r\n[a.b]\r\nc = 3\r\n'''", "1970-01-01")
        .replace("1999-01-01", "1980-10-11");
    assert_eq!(fs::read_to_string(&path)?, expected);
    let tree: Table = toml::from_str(&expected).unwrap();
    assert_eq!(tree["a.b"]["c"].as_str(), Some("new \"value\""));
    Ok(())
}

#[test]
fn missing_keys_go_to_the_correct_table() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let original = "a.b.x = 1\r\n[empty] # no keys\r\n  [next]\r\nv=true";
    fs::write(&path, original)?;
    Document::open(&path)?.batch_write(|b| {
        b.key("root").value::<bool>(false);
        b.section("a").section("b").key("new").value::<i32>(2);
        b.section("empty").key("n").value::<f64>(3.0);
        b.section("next")
            .key("extra")
            .value::<Datetime>("2026-03-01T10:20:30Z");
        b.section("new.name")
            .section("中")
            .key("a#b")
            .value::<String>("\\\n");
    })?;
    let updated = fs::read_to_string(path)?;
    assert!(!updated.replace("\r\n", "").contains('\n'));
    let t: Table = toml::from_str(&updated).unwrap();
    assert_eq!(t["a"]["b"]["new"].as_integer(), Some(2));
    assert_eq!(t["root"].as_bool(), Some(false));
    assert_eq!(t["empty"]["n"].as_float(), Some(3.0));
    assert!(t["next"]["extra"].is_datetime());
    assert_eq!(t["new.name"]["中"]["a#b"].as_str(), Some("\\\n"));
    Ok(())
}

#[test]
fn row_selector_is_per_header_not_per_matching_key() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let original = "[[r]]\nx=1\n[[r.sub]]\nk='old'\n[[r]]\n# no x\n[[r.sub]]\nk='same'\n[[r.sub]]\nk='same'\n[[r]]\nx=3\n";
    fs::write(&path, original)?;
    Document::open(&path)?.batch_write(|b| {
        b.section("r").at(1).key("x").value::<i64>(2);
        b.section("r")
            .at(1)
            .section("sub")
            .at(1)
            .key("k")
            .value::<String>("changed");
        b.section("r").at(2).key("x").value::<i64>(4);
    })?;
    let doc: Table = toml::from_slice(&fs::read(&path)?).unwrap();
    assert_eq!(doc["r"][0]["x"].as_integer(), Some(1));
    assert_eq!(doc["r"][1]["x"].as_integer(), Some(2));
    assert_eq!(doc["r"][2]["x"].as_integer(), Some(4));
    assert_eq!(doc["r"][1]["sub"][0]["k"].as_str(), Some("same"));
    assert_eq!(doc["r"][1]["sub"][1]["k"].as_str(), Some("changed"));
    Ok(())
}

#[test]
fn conflicts_and_bad_dates_leave_the_previous_file_untouched() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let input = "x=1\ny={k=2}\n[[r]]\na=3\n[[r]]\na=4\n";
    fs::write(&path, input)?;
    let mut doc = Document::open(&path)?;
    for invalid in [
        "1900-2-29",
        "2026-2-30",
        "1970-1-1\nx=5",
        "-1-1",
        "2025-0-1",
        "2020-001-1",
        "2020-1-1-",
        "2020-1",
    ] {
        assert!(
            doc.batch_write(|b| {
                b.key("x").value::<i64>(42);
                b.key("time").value::<Date>(invalid);
            })
            .is_err()
        );
    }
    assert!(
        doc.batch_write(|b| {
            b.key("x").value::<i64>(1);
            b.key("x").value::<i64>(2);
        })
        .is_err()
    );
    assert!(
        doc.batch_write(|b| {
            b.key("foo").value::<i32>(1);
            b.section("foo").key("bar").value::<i32>(2);
        })
        .is_err()
    );
    assert!(
        doc.batch_write(|b| b.section("y").section("k").key("no").value::<i32>(3))
            .is_err()
    );
    assert!(
        doc.batch_write(|b| b.section("r").key("a").value::<i32>(7))
            .is_err()
    );
    assert!(
        doc.batch_write(|b| b.section("r").at(2).key("a").value::<i32>(7))
            .is_err()
    );
    assert!(
        doc.batch_write(|b| b.key("r").value::<String>("lost"))
            .is_err()
    );
    assert_eq!(doc.batch_write(|_| {})?.written_bytes, 0);
    assert_eq!(fs::read_to_string(&path)?, input);
    Ok(())
}

#[test]
fn editor_can_preview_and_roll_back_overlap() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    fs::write(&path, "a=1\nb=2\n")?;
    let mut ed = Editor::open(&path)?;
    ed.replace(2..3, "old")?;
    assert!(
        ed.batch(|b| {
            b.key("b").value::<bool>(true);
            b.key("a").value::<bool>(false);
        })
        .is_err()
    );
    let mut preview = Vec::new();
    ed.plan()?.write_to(&mut preview)?;
    assert_eq!(preview, b"a=old\nb=2\n");
    ed.clear();
    assert_eq!(ed.batch(|b| b.key("a").value::<i64>(111))?, 1);
    let dest = dir.path().join("output");
    ed.plan()?.save(
        &dest,
        SaveOptions {
            clone_unchanged: false,
            block_bytes: 2,
            sync_file: false,
        },
    )?;
    assert_eq!(fs::read(dest)?, b"a=111\nb=2\n");
    assert_eq!(fs::read(path)?, b"a=1\nb=2\n");
    Ok(())
}

#[test]
fn same_logical_path_across_five_spellings() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    for original in [
        "[a.b]\nc=1 # keep\n",
        "[a]\nb.c=1 # keep\n",
        "a.b.c=1 # keep\n",
        "[a]\nb={ c=1 } # keep\n",
        "a = { b = { c=1 } } # keep\n",
        "a = { b.c=1 } # keep\n",
        "a = { b = {\n c=1, # keep\n } }\n",
        "a = { b = { list = ['}',','], c=1 # keep\n } }\n",
    ] {
        fs::write(&path, original)?;
        let mut doc = Document::open(&path)?;
        doc.batch_write(|b| {
            b.set::<i64>(&["a", "b", "c"], 42);
            b.set::<Date>(&["a", "b", "start"], "1970-1-1");
            b.set::<String>(&["a", "b", "label"], "# ],} \"");
        })?;
        let out = fs::read_to_string(&path)?;
        assert!(out.contains("# keep"));
        let tree = toml::from_str::<Table>(&out).unwrap_or_else(|e| panic!("{out}: {e}"));
        let table = &tree["a"]["b"];
        assert_eq!(table["c"].as_integer(), Some(42));
        assert_eq!(
            table["start"].as_datetime().unwrap().to_string(),
            "1970-01-01"
        );
        assert_eq!(table["label"].as_str(), Some("# ],} \""));
    }
    Ok(())
}

#[test]
fn empty_inline_and_missing_descendants_stay_with_their_parent() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    fs::write(
        &path,
        "[[r]]\nx = {}\n[r.sub]\nv=0\n[[r]]\nx = {}\n[r.sub]\nv=0\n",
    )?;
    Document::open(&path)?.batch_write(|b| {
        b.section("r")
            .at(0)
            .section("x")
            .section("y")
            .key("k")
            .value::<bool>(true);
        b.section("r")
            .at(0)
            .section("sub")
            .section("new")
            .key("a")
            .value::<i32>(4);
    })?;
    let result = fs::read_to_string(&path)?;
    let t: Table = toml::from_str(&result).unwrap();
    assert_eq!(t["r"][0]["x"]["y"]["k"].as_bool(), Some(true));
    assert_eq!(t["r"][0]["sub"]["new"]["a"].as_integer(), Some(4));
    assert!(t["r"][1]["x"].as_table().unwrap().is_empty());
    assert!(t["r"][1]["sub"].get("new").is_none());
    Ok(())
}

#[test]
fn unchanged_scalars_preserve_exact_spelling_and_skip_publication() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let input = "i = 0x10\nf = 2.5e+0\ns = \"\\u0061\"\nd = 1970-01-01\nl = 'literal'\nt = 2000-02-29 12:30:00Z\n";
    fs::write(&path, input)?;
    let mut doc = Document::open(&path)?;
    let stats = doc.batch_write(|b| {
        b.key("i").value::<i64>(16);
        b.key("f").value::<f64>(2.5);
        b.key("s").value::<String>("a");
        b.key("d").value::<Date>("1970-1-1");
        b.key("l").value::<String>("literal");
        b.key("t").value::<Datetime>("2000-02-29T12:30:00Z");
    })?;
    assert_eq!(stats.tasks, 0);
    assert!(!stats.cloned);
    assert_eq!(fs::read_to_string(&path)?, input);
    doc.batch_write(|b| {
        b.key("d").value::<String>("1970-01-01");
        b.key("l").value::<String>("replaced");
    })?;
    assert_eq!(
        fs::read_to_string(path)?,
        input
            .replace("literal", "replaced")
            .replace("1970-01-01", "\"1970-01-01\"")
    );
    Ok(())
}

#[test]
fn merge_worker_commands_before_conflict_checks() -> io::Result<()> {
    use shiori_edit::Batch;
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let mut doc = Document::create(&path)?;
    let prepare = |name| {
        let mut batch = Batch::new();
        batch.set::<Date>(&["a", "b", name], "1970-1-1");
        batch
    };
    let (mut first, second) = rayon::join(|| prepare("first"), || prepare("second"));
    first.extend(second);
    doc.apply(first)?;
    let out = fs::read_to_string(&path)?;
    assert_eq!(out, "[a.b]\nfirst = 1970-01-01\nsecond = 1970-01-01\n");
    let mut dup = prepare("first");
    dup.extend(prepare("first"));
    assert!(doc.apply(dup).is_err());
    assert_eq!(fs::read_to_string(path)?, out);
    Ok(())
}

#[test]
fn insertion_before_an_inline_comment_preserves_delimiters_and_spacing() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    fs::write(&path, "a = { b = { x=1, }, z = 2 } # original\n")?;
    Document::open(&path)?.batch_write(|b| {
        b.set::<i64>(&["a", "b", "x"], 100);
        b.set::<i64>(&["a", "b", "y"], 200);
        b.set::<i64>(&["a", "b", "z"], 300);
    })?;
    assert_eq!(
        fs::read_to_string(path)?,
        "a = { b = { x=100, y = 200, z = 300, }, z = 2 } # original\n"
    );
    Ok(())
}

#[test]
fn sparse_parallel_targets_ignore_submission_and_thread_order() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let row = "[[r]]\nx = 1\nmsg = 'text'\n";
    let count = 96_000;
    let input = row.repeat(count);
    fs::write(&path, &input)?;
    let mut ordinals = [0, 63, 64, 65, 21_000, 41_943, 50_012, 95_999];
    let mut expected = input.clone().into_bytes();
    for &i in &ordinals {
        expected[i * row.len() + 10] = b'9';
    }
    for n in [1, 2, 4, 10] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap();
        ordinals.reverse();
        let mut ed = Editor::open(&path)?;
        pool.install(|| {
            ed.batch(|b| {
                for i in ordinals {
                    b.section("r").at(i).key("x").value::<i32>(9);
                }
            })
        })?;
        let mut output = Vec::new();
        ed.plan()?.write_to(&mut output)?;
        assert!(output == expected, "incorrect range with {n} workers");
    }
    Ok(())
}

#[test]
fn false_parallel_cut_in_multiline_value_recovers_original_ordinals() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let row = "[[r]]\nx=1\n";
    let side = row.repeat(60_000);
    let center = format!(
        "[[r]]\nmessage='''{}\n[[r]]\nx=77\n'''\nx=8\n",
        "m".repeat(90)
    );
    let input = format!("{side}{center}{side}");
    fs::write(&path, &input)?;
    let mut ed = Editor::open(&path)?;
    ed.batch(|b| {
        b.section("r").at(60_000).key("x").value::<i32>(6);
        b.section("r").at(60_001).key("x").value::<i32>(2);
    })?;
    let mut result = Vec::new();
    ed.plan()?.write_to(&mut result)?;
    assert!(
        result
            == input
                .replace("x=8\n[[r]]\nx=1", "x=6\n[[r]]\nx=2")
                .as_bytes()
    );
    Ok(())
}

#[test]
fn malformed_suffix_and_missing_row_abort_the_batch() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let good = "[[r]]\nx=0\n".repeat(120_000);
    for input in [format!("{good}bad='''unclosed"), good] {
        fs::write(&path, &input)?;
        let error = Document::open(&path)?
            .batch_write(|b| {
                b.section("r").at(0).key("x").value::<i32>(1);
                b.section("r").at(120_000).key("x").value::<i32>(1);
            })
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::NotFound
        ));
        assert!(fs::read(&path)? == input.as_bytes());
    }
    Ok(())
}

#[test]
fn inserting_a_root_key_preserves_all_official_valid_documents() -> io::Result<()> {
    use std::collections::BTreeSet;
    let cases: BTreeSet<_> = toml_test_data::version("1.1.0").collect();
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let mut count = 0;
    for case in toml_test_data::valid().filter(|v| cases.contains(v.name())) {
        let expected = toml::from_slice::<Table>(case.fixture()).unwrap();
        fs::write(&path, case.fixture())?;
        let mut ed = Editor::open(&path)?;
        ed.batch(|b| b.set::<i64>(&["shiori_probe_037"], 42))
            .unwrap_or_else(|e| panic!("{:?}: {e}", case.name()));
        let mut out = Vec::new();
        ed.plan()?.write_to(&mut out)?;
        let mut actual =
            toml::from_slice::<Table>(&out).unwrap_or_else(|e| panic!("{:?}: {e}", case.name()));
        assert_eq!(
            actual.remove("shiori_probe_037").unwrap().as_integer(),
            Some(42)
        );
        assert_eq!(
            format!("{expected:?}"),
            format!("{actual:?}"),
            "{:?}",
            case.name()
        );
        count += 1;
    }
    assert!(count >= 218);
    Ok(())
}
