![Shiori — A CPU-parallel, streaming TOML parsing and editing library for Rust](assets/shiori.png)

**English** ｜ [中文](readme_zh.md)

# Shiori

Shiori parses and edits large TOML files on multiple CPU cores. Decode records straight into Rust structs, or change a few values while preserving every untouched byte, including comments and whitespace. The parser and editor work independently. All three crates forbid unsafe code in their own sources.

## Installation

```toml
[dependencies]
shiori-parse = "0.2"
serde = { version = "1", features = ["derive"] }
shiori-edit = "0.2"
```

For parsing, add [`shiori-parse`](https://crates.io/crates/shiori-parse) and Serde. The parser re-exports its [derive macros](https://crates.io/crates/shiori-parse-derive). For editing, [`shiori-edit`](https://crates.io/crates/shiori-edit) works on its own. The file examples use `tempfile` to create disposable directories. Run `cargo add tempfile` to try them.

To migrate from `par-toml` 0.2, replace the dependency with `shiori-parse` and change Rust paths from `par_toml::` to `shiori_parse::`. Import `TomlRow` and `TomlDecode` from `shiori_parse` as shown below.

[Parser API](https://docs.rs/shiori-parse/latest/shiori_parse/) · [Editor API](https://docs.rs/shiori-edit/latest/shiori_edit/) · [Latency charts](#measurements) · [Benchmarks](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/README.md)

| Task | API | Memory use |
| --- | --- | --- |
| Filter, aggregate or visit records | `Parser::stream`, `Parser::rows` | Borrow each row without keeping the whole document |
| Decode typed records | `shiori-parse` with `TomlDecode` and `TomlRow` | Workers borrow from a byte slice or string |
| Edit several paths in one pass | `Document::batch_write` or `Batch::set` | Tracks requested paths and a sparse index for repeated rows |
| Patch text or export a slice | `Editor` and `Plan` | Reads on demand and keeps patches and bounded buffers |
| Work with memory or custom storage | `Editor::from_source`, `Plan::write_into`, `write_parallel`, `write_delta` | Reads a `ReadAt` snapshot and writes to a slice or a `WriteAt` destination |
| Look up a key or line repeatedly | `Editor::index`, `index_lines` | Stores offsets only for selected keys or lines |
| Rewrite most rows | `Editor::rewrite_to` | Streams the output using fixed windows and one replacement at a time |
| Build a dynamic document | `shiori_parse::Table` or `Value` | Keeps the entire tree in memory |

## Decode records from bytes

```rust
use shiori_parse::{Chunks, Parser, TomlDecode, TomlRow};
use serde::Deserialize;

#[derive(Deserialize, TomlRow)]
struct Route<'a> {
    domain: &'a str,
    priority: u16,
}

#[derive(Deserialize, TomlDecode)]
struct Config<'a> {
    version: u32,
    #[serde(borrow)]
    #[parallel(rows)]
    routes: Chunks<Route<'a>>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = b"version = 1\n[[routes]]\ndomain = 'example.org'\npriority = 10\n";
    let (config, stats) = Parser::default().parse_slice::<Config>(bytes)?;
    assert_eq!(config.version, 1);
    let row = config.routes.iter().next().unwrap();
    assert_eq!((row.domain, row.priority), ("example.org", 10));
    assert_eq!(stats.general_blocks, 0);
    Ok(())
}
```

`Chunks<Route<'a>>` keeps each worker's allocation and iterates in source order. Use `Vec<Route<'a>>` to merge the blocks into one contiguous allocation. Use `&str` when every value can borrow from the input. Use `String` to own the decoded text, or `#[serde(borrow)]` with `std::borrow::Cow<'a, str>` to borrow plain text and allocate when unescaping requires it.

Use `shiori_parse::from_str::<Config>(text)` or `shiori_parse::from_slice::<Config>(bytes)` when you only need the decoded value. For a dynamic schema, request `shiori_parse::Table` or `shiori_parse::Value`. To control concurrency, create a reusable pool with `rayon::ThreadPoolBuilder` and call the parser inside `pool.install`. Shiori leaves the global pool unchanged.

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

Use `Document::open(path)` for an existing file. `create` fails if the path already exists. The closure queues edits. The outer call reports errors before publishing a new file. Both dates above become TOML local dates written as `1970-01-01`. The date encoder accepts unpadded months and days and rejects invalid calendar dates. `Datetime` accepts TOML timestamps. `String` takes a `&str` and escapes it. Pass booleans, integers and `f64` values directly.

All paths refer to the same input snapshot. Use `b.section("record").at(42).key("name").value::<String>("new")` to edit an existing array element, or `b.set::<Date>(&["a", "b", "c"], "1970-1-1")` for a simple path. See the [editor guide](https://docs.rs/shiori-edit/latest/shiori_edit/) for batch ordering and conflicts.

## Choose a loading mode

Use `Parser::stream` for a `Read + Send` source such as a file, or `Parser::rows` for bytes or text you already have. Each takes the bare name of the array of tables and its row type. Derive `TomlRow` on the record itself. You can skip the root struct and the intermediate `Vec` when you only need to consume records.

With `shiori-edit`, `STREAM` reads on demand and `editor.reader()` supplies a sequential reader. `FULL` loads once and `editor.as_bytes()` borrows the entire input. Both modes support the same edit planner, differential output and atomic replacement.

```rust
use shiori_parse::{Parser, TomlRow};
use serde::Deserialize;
use shiori_edit::{Editor, FULL, STREAM};

#[derive(Deserialize, TomlRow)]
struct Item<'a> {
    name: &'a str,
    active: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.toml");
    std::fs::write(&path, "[[item]]\nname = 'alpha'\nactive = true\n\
                           [[item]]\nname = 'beta'\nactive = false\n")?;

    let parser = Parser::default();
    let input = Editor::open_with_mode(&path, STREAM)?;
    parser.stream::<Item>("item", input.reader())
        .batch_bytes(8 * 1024 * 1024)
        .filter(|item| item.active)
        .for_each_ordered(|ctx, item| println!("{} {}", ctx.batch_offset, item.name))?;

    let input = Editor::open_with_mode(&path, FULL)?;
    let bytes = input.as_bytes().unwrap();
    let active = parser.rows::<Item>("item", bytes)
        .filter(|item| item.active)
        .count()?;
    assert_eq!(active, 1);

    let total = parser.rows::<Item>("item", bytes)
        .map(|item| item.name.len())
        .fold(|| 0usize, |n, _, len| *n += len)
        .reduce(|a, b| a + b)?;
    assert_eq!(total, 9);
    Ok(())
}
```

The first pipeline prints `0 alpha`. `ctx.batch_offset` is the start of the input batch in bytes. Rows in the same batch share it. The two in-memory queries each decode the input once.

| What the consumer needs | Operation |
| --- | --- |
| File order, shared output or mutable state | `for_each_ordered` runs the callback in source order. Use `try_for_each_ordered` for fallible output |
| Independent work per record | `par_for_each` or `try_par_for_each` lets workers call the consumer concurrently, with no ordering guarantee |
| A count or aggregate | `filter(...).count()` or `fold(init, step).reduce(merge)` keeps partial results local. Use an identity and an associative merge |
| Prefix fields | Call `.metadata::<Header>()?` before consuming rows. It returns the header and the remaining pipeline |

Choose the order explicitly at the terminal call. `for_each_ordered` runs the callback on the calling thread in file order. Workers can still decode, filter and map concurrently. Keep side effects in the final callback. Capturing read-only configuration is fine. A lock or shared atomic update per record can limit scaling.

The stream lends records for the duration of a callback. Stream metadata must own its data. With `rows`, both the metadata and the results can keep references into the original input. For nested tables or custom Serde behavior, add `#[parallel(serde)]` to the row type alongside `#[derive(Deserialize, TomlRow)]`.

**Migrating from 0.1.** Replace `Editor::for_each_row_batch` and the inner parse loop with `parser.stream::<Item>("item", editor.reader())`. Pass `std::fs::File::open(path)?` directly if you only need parsing. Use `parse_slice` or `parse_str` to keep a complete document or handle mixed layouts.

The streaming layout is an optional prefix followed by records of a single top-level table array. Prefer conventional `[[item]]` headers at the start of a line. Reads alternate between two windows of 8 MiB each by default. Set `batch_bytes` large enough for the metadata plus the first header and for each record with its trailing comments. An error cannot undo earlier callbacks. Parallel consumers may have already processed later rows. [Row benchmarks](benchmarks/README.md#decode-filter-and-count) compare ordered output, parallel consumers and reductions with the previous loop.

## Patch a file by byte range

```rust
use shiori_edit::{Editor, SaveOptions, quote};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("input.toml");
    std::fs::write(&source, "[[node]]\nname = 'old' # keep\n")?;
    let mut ed = Editor::open(&source)?;
    let index = ed.index(|h, k| h == "[[node]]" && k == "name")?;
    let first = index.get("[[node]]", "name", 0).unwrap();
    assert_eq!(first.line, 2);
    ed.replace(first.value.clone(), quote("new"))?;
    let plan = ed.plan()?;
    plan.save(&source, SaveOptions::default())?;
    assert_eq!(std::fs::read_to_string(source)?, "[[node]]\nname = \"new\" # keep\n");
    Ok(())
}
```

Use `find` for a single lookup, or supply a byte range directly if you already know it. The editor preserves whitespace, comments and escapes outside the selected ranges without building an object graph. By default it tries a copy-on-write clone, writes changed ranges in parallel and atomically replaces the target. A change in length can move some or all of the suffix. The lexical index matches the original spelling and does not validate every TOML rule. See [slicing and save guarantees](https://docs.rs/shiori-edit/latest/shiori_edit/).

## Select one large field

| Attribute | Field type | Layout used by the parallel path |
| --- | --- | --- |
| `#[parallel(rows)]` | `Vec<T>` or `Chunks<T>` with `TomlRow` | A trailing sequence such as `[[routes]]`. Workers fill structs directly |
| `#[parallel(serde_rows)]` | The same containers with `Deserialize + Send` rows | The full TOML grammar per block, including subtables such as `[routes.options]` |
| `#[parallel(array)]` | `Vec<T>` or `Chunks<T>` | A final root array on one or more lines, split at commas |
| `#[parallel(tables)]` | `BTreeMap<String, T>` | Trailing subtables such as `[group.name]`. Key collisions trigger a fallback |

Choose one field on the root struct. Serde decodes the preceding metadata. The parser looks for a conventional, bare-key header at the start of a line within a 1 MiB probe. Interleaved keys, long values that cross block boundaries and other layouts can trigger a full `toml::from_slice` or `toml::from_str` parse. That can increase both latency and peak memory.

For named fields, `TomlRow` supports `rename`, `default`, `borrow`, `Option`, booleans, common integer and floating-point types, strings, local dates, fixed arrays and `Vec`. It first matches `key = value` in declaration order. Generated field dispatch handles out-of-order and quoted keys. Unusual numbers, nested tables and custom Serde behavior can still require the general parser. Use `#[parallel(serde)]` on a row or `#[parallel(serde_rows)]` on the root field to select it explicitly.

## String decoding and synchronization

- Generated decoders handle all four [TOML 1.1 string forms](https://toml.io/en/v1.1.0#string) directly. Each worker uses [cuJSON's escaped-quote idea](https://github.com/AutomataLab/cuJSON/blob/master/cujson/parse_standard_json.cu#L692-L750) to distinguish quotes from escaped data. A local bitmap covers 16 bytes, with one bit carried into the next word. Shiori decodes Unicode scalars and multiline continuations in the same pass. Literal strings preserve backslashes.
- Records and flat string arrays share boundary checks. Workers propose independent cuts and verify them before delivering rows. A header or comma inside a string cannot split a value. There is no document-wide character bitmap or per-row synchronization in the decoder. Ordered callbacks coordinate once per block of results. Unordered consumers and reductions consume rows inside the decoding loop.
- The default target is 256 KiB, configurable with `Parser::default().block_bytes(n)`. STREAM can use smaller tasks within a window. Workers validate byte input with `simdutf8`. A document prefix must be complete and cannot define the selected array. Each record block belongs to the same top-level array of tables.
- Ordinary tables and numeric arrays allow up to eight local retries at uncertain cuts. Comments in root arrays or overlapping table subtrees can require a full parse. Keep custom deserializers free of side effects because decoding can be retried before delivery.
- Check `RowStats::general_rows` after visiting rows. For complete documents, `Stats::path` reports `Direct`, `BlockParser`, `Tables` or `Reference`. A valid escape alone never sends a supported string field to the general parser. Malformed input can still use it for diagnostics.

## Measurements

### Shiori 0.2 · Row consumption on Apple M4

With ten workers, decoding and counting matching records in 100 MiB took **9.54 ms** from memory and **13.75 ms** from an 8 MiB stream with warm file cache. The stream peaked at **19.28 MiB** RSS. Ordered callbacks took 14.62 ms from the stream. All six methods found the same 125,765 matches.

![Filter and count on ten threads. Streaming took 13.75 ms with local sums, 36.79 ms with the Vec loop and 50.71 ms with a Rayon adapter for toml-spanner.](benchmarks/charts/en/m4-rows.png)

On a separate 10 MiB sample with an escaped string in every row, the ordered callback took **3.41 ms** with bitmap decoding and 29.57 ms with the general parser forced on each row. A toml-spanner adapter that knew the exact record width took 2.72 ms. [Escape comparison](benchmarks/charts/en/m4-escapes.png) · [Thread scaling](benchmarks/charts/en/m4-scale-rows.png) · [Methods and raw results](benchmarks/README.md#decode-filter-and-count)

The earlier experiments below cover other outputs, including full documents and file edits. Their STREAM measurements used the 0.1 batch reader.

### Matched file loading

On a netcup VM with four threads and a 100 MiB input, reading the file and returning a contiguous `Vec` took 82.29 ms with Shiori FULL and 239.58 ms with a parallel adapter for toml-spanner. STREAM consumed and released batches in 82.01 ms. Median peak memory was 25.60 MiB for STREAM and 236.90 MiB for FULL. Finding 62 values took 33.10 ms on the first STREAM query and 0.74 ms with the same editor's index, excluding the save.

![100 MiB file decode. With four threads, FULL takes 82.29 ms with Shiori and 239.58 ms with partitioned toml-spanner. STREAM consumes each batch separately.](benchmarks/charts/en/modes-decode.png)

[Timing boundaries and baseline code](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/modes.md) · [Lookup](benchmarks/charts/en/modes-lookup-4.png) · [Save](benchmarks/charts/en/modes-save.png)

### netcup · 4 vCPUs · locked input

With the same 100 MiB input loaded and locked before timing, going from one to four threads reduced chunked decoding from 147.30 to 49.69 ms and path lookup from 83.68 to 25.41 ms. Four threads produced a contiguous `Vec` in 66.97 ms with Shiori and 297.32 ms with the parallel toml-spanner adapter.

With known edit offsets, rendering a complete output in memory fell from 7.72 to 4.02 ms. With source pages locked, writing a complete file to ext4 took 136.21 ms with one thread and 136.78 ms with four. This filesystem did not clone files, so each run wrote all 100 MiB for 62 equal-length edits totaling 852 bytes.

![Decode latency with locked input on one, two and four threads. At four threads Shiori takes 66.97 ms for a contiguous Vec and 49.69 ms for Chunks.](benchmarks/charts/en/linux-decode.png)

[Method and reproduction](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/linux.md) · [Raw measurements](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/netcup.txt) · [Lookup](benchmarks/charts/en/linux-lookup.png) · [Memory output](benchmarks/charts/en/linux-output.png) · [Filesystem writes](benchmarks/charts/en/linux-files.png)

### Apple M4 · 10 cores · external APFS drive

These runs used a dense variant of the [100 MiB SampleTestFiles fixture](https://www.sampletestfiles.com/sample-files/toml/100mb/). Its 627,991 records have a consistent field order that favors direct typed decoding.

- With ten threads and the same contiguous `Vec` output, Shiori took 16.88 ms and the Rayon adapter for toml-spanner took 42.95 ms, a 2.54× speedup. In an earlier run, keeping Shiori's chunked output reduced the time from 76.90 ms on one thread to 11.95 ms on ten.
- Finding 62 names by ordinal and building a patch plan without a prior index took 10.74 ms and 4.80 MiB peak RSS on ten threads. A parallel lexer plus toml-spanner on selected rows took 20.21 ms. Fixed-layout Rust and C++ searches took 3.49 and 3.96 ms, but both chose the wrong record on valid TOML containing a header inside a multiline string.
- With differential saves on APFS, three process medians were 34.83, 43.22 and 38.91 ms. USB SSD latency varied significantly.
- Building a complete generic tree took 378.26 ms on ten threads. Single-threaded toml-spanner took 292.07 ms and C++ toml++ took 748.75 ms.
- With known offsets, cloning the file and applying 62 patches wrote 852 bytes explicitly. Two ten-thread runs had medians of 33.30 and 25.40 ms. Single-threaded C++ `mmap + writev` was faster for a forced full rewrite on this drive.
- Rewriting all 627,991 names via `rewrite_to` took 2.47 seconds including input and output, with 2.58 MiB peak RSS.

![Apple M4, typed Vec from 100 MiB in memory. At ten threads Shiori takes 16.88 ms and partitioned toml-spanner takes 42.95 ms.](benchmarks/charts/en/m4-decode.png)

[Methods and comparisons](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/README.md) · [Raw measurements](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/m4-strong.txt) · [Lookup](benchmarks/charts/en/m4-plan.png) · [APFS save](benchmarks/charts/en/m4-save.png) · [Thread scaling](benchmarks/charts/en/m4-scale-decode.png)

## Tests and reproduction

```sh
cargo test --locked --workspace --release
cargo clippy --locked --workspace --all-targets -- -D warnings
```

The tests use the TOML 1.1 [toml-test](https://github.com/toml-lang/toml-test) corpus via `toml-test-data`. They compare 218 valid documents with the Serde result from `toml`, and compare errors and byte spans on 494 invalid documents. All 280 extracted string literals stay on the direct path in typed documents, in-memory rows and streams. Tests exhaust all 65,536 backslash masks with both possible incoming carry bits. Editor tests cover 696 values, their starting lines and preservation of the original bytes. Invalid-input tests cover lossless reads and retaining the previous destination on validation failure.

The following optional commands run from the repository root. Builds and tests never run these scripts or download sample files.

```sh
./fixtures/generate.sh
./benchmarks/compare.sh strong
```

The generator needs Node 24 and curl. Cross-language runs also need Python 3 and a C++20 compiler. The scripts download and execute a third-party generator and compile a third-party header. Omit `strong` to run the full suite. See the [benchmark guide](https://github.com/ShirabeNetwork/Shiori/blob/main/benchmarks/README.md).

## License

Copyright (c) 2026 ShirabeNetwork. Distributed under [MIT + No Capture 1.1](https://github.com/ShirabeNetwork/Shiori/blob/main/LICENSE) (`LicenseRef-MITNC-1.1`), a [source-available license](https://github.com/the-shop/mitnc/tree/v1.1) with additional restrictions.
