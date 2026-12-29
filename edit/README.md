![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](../assets/shiori.png)

**English** ｜ [中文](readme_zh.md)

# shiori-edit

Read, slice and edit large TOML files by byte range. The editor accepts a regular file, a borrowed byte slice or your own seekable source. By default it keeps a file handle, patches, a bounded index and working buffers. It works independently of Serde and the Shiori parser, without mapping the whole file or building a document tree.

```sh
cargo add shiori-edit
```

The file examples use `tempfile` to create disposable directories. Run `cargo add tempfile` to try them. [Editor API](https://docs.rs/shiori-edit/latest/shiori_edit/) · [Parallel parser guide](https://docs.rs/par-toml/latest/par_toml/)

## Choose STREAM or FULL

```rust
use shiori_edit::{Document, Editor, FULL, STREAM};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[r]]\nx = 1\n")?;
    let mut doc = Document::open(&path)?.with_mode(STREAM);
    doc.batch_write(|b| b.section("r").at(0).key("x").value::<i32>(2))?;
    let ed = Editor::open_with_mode(&path, FULL)?;
    assert_eq!(ed.as_bytes().unwrap(), b"[[r]]\nx = 2\n");
    Ok(())
}
```

`Editor::open` and `Document::open` default to `STREAM` and read from a regular file on demand. `FULL` loads a contiguous buffer once when the editor opens. A `Document` reopens its file on each batch, so FULL reloads the file each time. Both modes retain the original file handle. The output strategy is independent of the loader. FULL can save only changed ranges, and STREAM can emit a complete output.

`for_each_row_batch(name, limit, visit)` feeds a decoder in source order. The callback receives the starting byte offset and a borrowed slice. FULL and existing contiguous inputs pass the whole document in one call. STREAM keeps at most `limit` bytes of input plus a header probe, carrying the remaining bytes into the next batch.

For multiple batches, supply an optional metadata prefix followed by top-level `[[name]]` rows with the same bare key and conventional brackets. The prefix plus the first row and each subsequent row must fit individually. Large batches use the parallel lookup algorithm to prove a cut. A header inside a multiline string can trigger a lexical rescan. Use FULL for mixed layouts. The callback interface does not validate the whole document or roll back earlier calls after a later error.

## Commit a batch of edits

```rust
use shiori_edit::{Date, Document};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut document = Document::create(dir.path().join("dates.toml"))?;
    let stats = document.batch_write(|b| {
        b.section("a").section("b").key("c").value::<Date>("1970-1-1");
        b.section("1").section("2").key("3").value::<Date>("1970-1-1");
    })?;
    assert!(stats.written_bytes > 0);
    Ok(())
}
```

Use `Document::open(path)` for an existing file. `create` fails if the path already exists. The closure queues edits and the outer call reports errors before publishing. Both dates above become TOML local dates written as `1970-01-01`. Months and days may omit leading zeroes. An invalid calendar date fails the entire batch. `Datetime` accepts TOML timestamps, and `String` accepts and escapes a `&str`. Pass booleans, integers and `f64` values directly.

Each path component is a literal key. `section("a.b")` names one key containing a dot, while `section("a").section("b")` descends two levels. Lookup decodes quoted keys and recognizes ordinary tables, dotted keys and inline tables. Replacing a value replaces its delimiters and any comments inside that value. New keys are inserted into the matching table or inline table. Missing ordinary tables can be created. For inserted lines the editor follows the first LF or CRLF in the first 4,096 bytes and defaults to LF.

### Prepare and combine commands

```rust
use shiori_edit::{Batch, Date, Editor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("records.toml");
    std::fs::write(&path, "[[record]]\nname='A'\n[[record]]\nname='B'\n")?;

    let mut changes = Batch::new();
    changes.set::<Date>(&["meta", "date"], "1970-1-1");
    changes.section("record").at(1).key("name").value::<String>("C");
    let mut editor = Editor::open(&path)?;
    editor.stage(changes)?;
    let plan = editor.plan()?;
    let mut preview = vec![];
    plan.write_to(&mut preview)?;
    assert!(std::str::from_utf8(&preview)?.contains("name='C'"));
    Ok(())
}
```

- Build independent `Batch` values on different threads and combine them with `extend` in the order you want. `Document::apply(batch)` uses the same planner as `batch_write`. To preview changes or save to another path, use `Editor::stage(batch)` or `Editor::batch(|b| …)` and then `plan()`.
- All commands refer to the original snapshot. Duplicate targets, conflicting value and table paths, missing row ordinals and references to nonexistent rows produce errors. Earlier staged patches do not shift these coordinates. If a new value depends on a previous write, commit and read the result first.
- Keys added at the same position appear in command order. A missing table gets one header. Put high-level insertions at the same position in one batch. Use `replace`, `insert` or `splice` for raw byte patches.
- `section("record").at(1)` selects the second `[[record]]` even when other rows omit the selected key. Nested ordinals are relative to the parent element. `at` applies to arrays of tables, excluding inline arrays such as `record = [{...}]`. Batch lookup follows inline tables on demand up to 64 levels deep.
- For existing scalars up to 4 KiB, the planner compares values and tries to preserve equivalent spelling, including quotes, dates and numbers. Writing the integer 16 can leave `0x10` intact. When every command is a no-op, the original file stays in place. Longer values are replaced directly to avoid loading a huge string just for comparison.
- Batch edits assume valid TOML. They check path conflicts and lexical structure. For full validation before publishing, pair `Editor::batch` with `Plan::save_checked` and a validator.

### Parallel lookup

For sparse requests against one top-level array of tables, inputs of at least 1 MiB are candidates for parallel lookup. Each task reads a block of about 512 KiB plus its two header probes in one operation. Adjacent reads overlap by 8 KiB. STREAM reuses worker buffers and FULL borrows the input. Each wave handles at most 256 blocks and combines their row counts to compute global ordinals.

Each block initially records one offset per 16 rows. The merged index skips nearby entries. At 65,536 entries it keeps every other entry and doubles the spacing. On 64-bit targets the retained offsets take at most about 1 MiB, excluding working buffers and requests. Unselected simple scalars and flat arrays skip per-field events. Escapes, comments, multiline values and complex keys trigger a lexical scan of that block. A cut inside a multiline string, nested arrays of tables or mixed layouts can require a fresh scan in document order.

`Editor::clear()` drops staged patches and preserves the sparse index for the original snapshot. After a successful replacement of existing values, `Document` adjusts header offsets using the preserved spans. Insertions, layout changes and detected file replacements invalidate the index. The index lives in memory. Keep exclusive control of writes because file identity, length and timestamps cannot rule out every concurrent change.

## Match the original spelling

```rust
use shiori_edit::{Editor, SaveOptions, quote};
use std::fs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("settings.toml");
    fs::write(&path, "[[node]]\nname = 'old'  # keep\n")?;

    let mut ed = Editor::open(&path)?;
    let span = ed.find("[[node]]", "name", 0)?.unwrap();
    ed.replace(span, quote("A \"quoted\" name"))?;
    let plan = ed.plan()?;
    let mut preview = vec![];
    plan.write_slice(0..plan.len().min(64), &mut preview)?;
    assert!(preview.ends_with(b"  # keep\n"));

    let stats = plan.save(&path, SaveOptions::default())?;
    assert_eq!(stats.output_bytes, fs::metadata(&path)?.len());
    assert_eq!(fs::read(path)?, preview);
    Ok(())
}
```

- `find(header, key, occurrence)` stops at the requested zero-based occurrence. Use an empty header for the root and include the brackets for a table. Matching trims outer whitespace but keeps quotes, dots and internal spaces. The spellings `"a"` and `a` are distinct.
- `scan` visits assignments in order. The `value` range includes string delimiters or array brackets and excludes trailing whitespace and comments. Arrays and inline tables count as one value. A header inside a multiline string never counts as a separate header. The scan window is 128 KiB, a key or header may occupy at most 64 KiB, and the nesting limit is 1,024.
- `rewrite` selects multiple edits in one pass. Return `None` to keep a value or `Some(text)` to insert a raw TOML fragment. Use `quote` for string values. A scan failure leaves those edits unstaged.
- Lexical lookup can miss invalid escapes, type errors, duplicate keys and table conflicts. Raw byte operations also work on damaged or incomplete files. `save_checked` runs a read-only validator on the temporary file and keeps the old destination on failure. Memory use depends on your validator.

## Look up values repeatedly or edit by line

Use `find` or `rewrite` for a single pass. For repeated lookups, build a hash index once. Both indexes use original coordinates, so earlier changes leave subsequent patch positions intact. Rebuild these explicit indexes when you replace the source file.

```rust
use shiori_edit::{Editor, SaveOptions, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[node]]\nname = 'a'\n[[node]]\nname = 'b'\n")?;
    let mut ed = Editor::open(&path)?;
    let names = ed.index(|header, key| header == "[[node]]" && key == "name")?;
    let second = names.get("[[node]]", "name", 1).unwrap();
    assert_eq!(second.line, 4);
    ed.replace(second.value.clone(), quote("changed"))?;
    ed.plan()?.save(&path, SaveOptions::default())?;
    assert_eq!(std::fs::read_to_string(path)?, "[[node]]\nname = 'a'\n[[node]]\nname = \"changed\"\n");
    Ok(())
}
```

- `index` retains only selected headers and keys. Each spelling is stored once. A hash lookup finds a contiguous list of zero-based occurrences. `locations` returns all matches for a key. Each location holds three `u64` values for the starting line and the two ends of the value range. Container capacity and key strings use additional space.
- `index_lines` returns a `HashMap<u64, Range<u64>>`. For example, `let lines = ed.index_lines(|a| matches!(a.line, 20 | 300))?;` saves assignments starting on lines 20 and 300. Pass the range from `lines.get(&20)` to `replace`. Lines are one-based. Blank lines, comments and continuations of multiline values have no separate entry.
- Building either index takes one sequential pass. Subsequent lookups take constant time on average, excluding initial reads, sorting and saving. Use `replace` directly if you have the original byte range.

## Input and output coordinates

`replace`, `insert`, `delete` and `splice` use half-open byte ranges in the original file. All offsets are `u64`. Insertions at one location keep submission order and precede a replacement at that location. `plan()` rejects overlapping edits. `splice` can reference any original range, including one overlapping the replaced bytes. Choose valid UTF-8 and TOML boundaries for raw patches.

`Editor::read_at` reads the original. `Plan::read_at`, `write_slice` and `slice` use coordinates after editing. A binary search locates the first segment without reading the prefix. `slice` returns a new zero-based plan that you can slice again or save in parallel. `segments()` iterates over output ranges and their source spans or replacement bytes.

```rust
use shiori_edit::{Editor, SaveOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("in.toml");
    std::fs::write(&path, "x = 10\ny = 20\n")?;
    let mut ed = Editor::open(&path)?;
    ed.splice(11..13, 4..6)?;
    ed.insert(0, "# edited\n")?;
    let plan = ed.plan()?;
    let tail = plan.slice(plan.len()-7..plan.len())?;
    let out = dir.path().join("tail.toml");
    tail.save(&out, SaveOptions::default())?;
    assert_eq!(std::fs::read(out)?, b"y = 10\n");
    Ok(())
}
```

## Separate input and output

File and memory adapters use the same lookup, slicing and planning code with `std` and Rayon. If the bytes already reside in memory, borrow the slice directly. Parallel scans of simple records read the borrowed windows. This example lets workers fill disjoint ranges of a separate output buffer.

```rust
use shiori_edit::{Date, Editor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let src = b"[a.b]\nc = 2000-01-01 # date\n";
    let mut ed = Editor::from_source(src.as_slice());
    ed.batch(|b| {
        b.section("a").section("b").key("c").value::<Date>("1970-1-1");
    })?;
    let plan = ed.plan()?;
    let mut out = vec![0; usize::try_from(plan.len())?];
    plan.write_into(&mut out, 512 * 1024)?;
    assert_eq!(out, b"[a.b]\nc = 1970-01-01 # date\n");
    Ok(())
}
```

- A custom `ReadAt` source provides a fixed `source_len` and concurrent `read_exact_at`. It may expose a contiguous view through `as_bytes` and check its snapshot in `unchanged`. Keep the content stable throughout the edit.
- `write_into` requires a destination of exactly `plan.len()` bytes. Use `write_to` for an ordinary stream. For parallel positional output, implement `WriteAt`, set the destination length first and call `write_parallel(&target, block_bytes)`. The standard `File` type implements this trait. Open it with append mode disabled.
- Use `write_delta` only on an **independent copy** of the original, already sized to the output length. The method skips source ranges that remain at the same offsets. Because you provide the copy, `SaveStats::cloned` is `false`. An empty destination or the original input itself will produce incorrect results.
- These low-level methods can leave partial output on error. You control staging and publication. For automatic cloning, staging and atomic replacement, use `save` on a plan from `Editor::open`, or call `Document::batch_write`.

## Sparse edits and dense rewrites

File saves use the current Rayon pool. The editor stages a file in a private temporary directory inside the destination directory. When the filesystem supports copy-on-write cloning, the editor clones the original and writes only changed or shifted ranges. If insertions and deletions cancel out, the realigned suffix can be reused. Inserting a single byte at the start can force the entire suffix to move.

When cloning is unavailable or `clone_unchanged: false` is set, workers produce the complete file in disjoint output blocks. A single rename publishes the result. The default block size is 512 KiB and can be set between 1 byte and 64 MiB. `written_bytes` counts explicit logical writes. Actual disk traffic also depends on caching and the filesystem.

Plan memory grows with the number of edits and replacement text, plus up to one block buffer per worker. `write_to` and `write_slice` stream to an independent `Write` destination. If most lines change, use `rewrite_to` with an empty edit list. It keeps only the current replacement and three 128 KiB windows. The example uses a sink that you can replace with a pipe.

```rust
use shiori_edit::{Editor, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("rows.toml");
    std::fs::write(&path, "[[node]]\nname = 'old'\n".repeat(100))?;
    let ed = Editor::open(path)?;
    let count = ed.rewrite_to(std::io::sink(), |a| {
        (a.header == "[[node]]" && a.key == "name").then(|| quote("new"))
    })?;
    assert_eq!(count, 100);
    Ok(())
}
```

## Save guarantees

- To replace the source, call `plan.save(source_path, options)` and reopen the file afterward. Stream output needs an independent destination and can leave a written prefix on error.
- Prevent concurrent changes to the source and destination. Metadata checks catch only some external mutations. Saving to a symlink is rejected. On Unix, the editor retains the destination's ordinary permission bits, or takes them from the source for a new file. Ownership, hard links, ACLs and extended attributes may change.
- The default skips `fsync`. Set `sync_file: true` to sync the file before renaming. Crash recovery may also require syncing the destination directory. Atomic replacement depends on the target filesystem.

## License

Copyright (c) 2026 ShirabeNetwork. Distributed under [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE) (`LicenseRef-MITNC-1.1`), a [source-available license](https://github.com/the-shop/mitnc/tree/v1.1) with additional restrictions.
