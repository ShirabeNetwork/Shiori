use shiori_edit::{Editor, SaveOptions, quote};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use tempfile::tempdir;
use toml::Table;

#[test]
fn official_values_are_complete_and_invalid_files_stay_editable() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let dest = dir.path().join("output");
    let cases: BTreeSet<_> = toml_test_data::version("1.1.0")
        .filter(|p| p.extension().is_some_and(|s| s == "toml"))
        .collect();
    let mut valid = 0;
    let mut invalid = 0;
    let mut values = 0;
    for case in toml_test_data::valid().filter(|v| cases.contains(v.name())) {
        let bytes = case.fixture();
        fs::write(&path, bytes)?;
        let mut ed = Editor::open(&path)?;
        let n = ed
            .rewrite(|a| {
                let line = bytes[..a.value.start as usize]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count() as u64
                    + 1;
                assert_eq!(a.line, line, "{:?}", case.name());
                let text =
                    std::str::from_utf8(&bytes[a.value.start as usize..a.value.end as usize])
                        .unwrap();
                let single = format!("x = {text}");
                let t: Table = toml::from_str(&single)
                    .unwrap_or_else(|e| panic!("{:?} {a:?}: {e}", case.name()));
                assert_eq!(t.len(), 1);
                Some(text.to_owned())
            })
            .unwrap_or_else(|e| panic!("{:?}: {e}", case.name()));
        values += n;
        let mut out = vec![];
        ed.plan()?.write_to(&mut out)?;
        assert_eq!(out, bytes, "{:?}", case.name());
        valid += 1;
    }
    fs::write(&dest, "previous = true")?;
    for case in toml_test_data::invalid().filter(|v| cases.contains(v.name())) {
        fs::write(&path, case.fixture())?;
        let ed = Editor::open(&path)?;
        let plan = ed.plan()?;
        let mut out = vec![];
        plan.write_to(&mut out)?;
        assert_eq!(out, case.fixture());
        let mut checked = false;
        let err = plan
            .save_checked(&dest, SaveOptions::default(), |staged| {
                let bytes = fs::read(staged)?;
                checked = true;
                toml::from_slice::<Table>(&bytes)
                    .map(|_| ())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            })
            .unwrap_err();
        assert!(checked, "{:?}: {err}", case.name());
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&dest)?, b"previous = true");
        invalid += 1;
    }
    assert_eq!(valid + invalid, cases.len());
    assert!(values > 200 && invalid > 400);
    println!("{valid} valid files with {values} values, {invalid} invalid files");
    Ok(())
}

#[test]
fn multiline_and_escaped_values_across_window_boundaries() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let tricky = r######"[["a=b#"]]
"x= #" = """line\
      continued \e\x41\u03A9\U0001F345 \"#
[[fake]]
x = 42
"""""
entries = [
  { n = "escaped \"#]", other = ['#', '}' ] }, # """ }
  { n = '''line
[[fake]]
''''' }
]  # keep me
[["a=b#"]]
"x= #" = 'real' # untouched"######
        .replace('\n', "\r\n");
    let header = r#"[["a=b#"]]"#;
    let key = r#""x= #""#;
    for boundary in 0..tricky.len() {
        let pad = format!("\u{feff}#{}\r\n", " ".repeat(128 * 1024 - 6 - boundary));
        let input = format!("{pad}{tricky}");
        fs::write(&path, &input)?;
        let mut ed = Editor::open(&path)?;
        let first = ed.find(header, key, 0)?.unwrap();
        let last = ed.find(header, key, 1)?.unwrap();
        assert_eq!(&input[last.start as usize..last.end as usize], "'real'");
        assert!(ed.find("[[fake]]", "x", 0)?.is_none());
        let index = ed.index(|_, k| k == key)?;
        assert_eq!(index.len(), 2);
        let loc = index.get(header, key, 1).unwrap();
        assert_eq!(loc.line, input.lines().count() as u64);
        assert_eq!(loc.value, last);
        let mut value = vec![0; (first.end - first.start) as usize];
        ed.read_at(first.start, &mut value)?;
        assert!(value.ends_with(b"\"\"\"\"\""));
        ed.replace(last, quote("new\n# \""))?;
        let mut out = vec![];
        ed.plan()?.write_to(&mut out)?;
        assert_eq!(out, input.replace("'real'", &quote("new\n# \"")).as_bytes());
        if boundary == 0 {
            let t = toml::from_slice::<Table>(&out).unwrap();
            assert_eq!(t["a=b#"][1]["x= #"].as_str(), Some("new\n# \""));
            assert!(t["a=b#"][0]["x= #"].as_str().unwrap().contains("\x1bAΩ🍅"));
        }
    }
    Ok(())
}

#[test]
fn scan_failure_rolls_back_and_find_can_stop_early() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    for bad in [
        "x=\n",
        "x = [1,2",
        "x={]",
        "x = '''open",
        "x = \"\\",
        "x = 'line\nbreak'",
        "x = 1\r",
    ] {
        let input = format!("ok = true\n{bad}");
        fs::write(&path, &input)?;
        let mut ed = Editor::open(&path)?;
        assert_eq!(ed.find("", "ok", 0)?, Some(5..9));
        assert!(ed.rewrite(|_| Some("false".into())).is_err());
        let mut out = vec![];
        ed.plan()?.write_to(&mut out)?;
        assert_eq!(out, input.as_bytes());
    }
    Ok(())
}

#[test]
fn quote_roundtrip_and_giant_line() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let controls = (0..=127).map(char::from).collect::<String>() + "終🦀";
    let quoted = quote(&controls);
    let doc: Table = toml::from_str(&format!("v={quoted}")).unwrap();
    assert_eq!(doc["v"].as_str(), Some(controls.as_str()));
    let line = format!("large = \"{}\"\nkey = 42", "#[]".repeat(1_000_000));
    fs::write(&path, line)?;
    let ed = Editor::open(&path)?;
    assert_eq!(ed.find("", "large", 0)?, Some(8..3_000_010));
    assert_eq!(ed.find("", "key", 0)?, Some(3_000_017..3_000_019));
    Ok(())
}

#[test]
fn dense_streaming_does_not_accumulate_edits_and_propagates_io_errors() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let row = "[[rows]]\nv = 'old' # keep\r\n";
    let input = format!(
        "{}x='{}'\n{}",
        row.repeat(10_000),
        "x".repeat(400_000),
        row.repeat(8000)
    );
    fs::write(&path, &input)?;
    let mut ed = Editor::open(&path)?;
    let mut out = vec![];
    let n = ed.rewrite_to(&mut out, |a| {
        Some(if a.key == "x" {
            "42".to_owned()
        } else {
            quote("終")
        })
    })?;
    assert_eq!(n, 18_001);
    let new = row.replace("'old'", "\"終\"");
    assert_eq!(
        out,
        format!("{}x=42\n{}", new.repeat(10_000), new.repeat(8000)).as_bytes()
    );
    assert_eq!(ed.plan()?.segments().count(), 1);
    let mut tiny = [0; 16];
    let error = ed.rewrite_to(&mut tiny[..], |_| None).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    ed.insert(0, "# comment\n")?;
    assert!(ed.rewrite_to(io::sink(), |_| None).is_err());
    Ok(())
}

#[test]
fn selective_indexes_support_repeated_tables_and_multiline_replacement() -> io::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input");
    let input = "name = 'root'\n[[node]]\nname = '''first\nname = 7\n''' # stay\n[[node]]\nname = 'second'\n";
    fs::write(&path, input)?;
    let mut ed = Editor::open(&path)?;
    let index = ed.index(|header, key| header == "[[node]]" && key == "name")?;
    let lines = ed.index_lines(|a| (3..=5).contains(&a.line))?;
    assert_eq!(lines.len(), 1);
    assert_eq!(index.locations("[[node]]", "name").len(), 2);
    assert!(index.get("", "name", 0).is_none());
    assert!(index.get("[[node]]", "name", 2).is_none());
    assert_eq!(index.get("[[node]]", "name", 0).unwrap().value, lines[&3]);
    ed.replace(lines[&3].clone(), quote("one"))?;
    let second = index.get("[[node]]", "name", 1).unwrap();
    assert_eq!(second.line, 7);
    ed.replace(second.value.clone(), quote("two"))?;
    ed.plan()?.save(&path, SaveOptions::default())?;
    assert_eq!(
        fs::read_to_string(path)?,
        "name = 'root'\n[[node]]\nname = \"one\" # stay\n[[node]]\nname = \"two\"\n"
    );
    Ok(())
}
