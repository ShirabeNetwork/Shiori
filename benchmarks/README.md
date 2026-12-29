**English** ｜ [中文](readme_zh.md)

# Shiori benchmarks

| Experiment | Latency charts (PNG) |
| --- | --- |
| M4 inline tables, locked input | [Typed Vec](charts/en/m4-inline.png) · [Filter and count](charts/en/m4-inline-count.png) |
| M4 row processing | [Filter and count](charts/en/m4-rows.png) · [Thread scaling](charts/en/m4-scale-rows.png) · [Escaped strings](charts/en/m4-escapes.png) |
| File loading | [Decode](charts/en/modes-decode.png) · [Lookup, 1 thread](charts/en/modes-lookup-1.png) · [Lookup, 4 threads](charts/en/modes-lookup-4.png) · [Save](charts/en/modes-save.png) |
| Linux, locked pages | [Decode](charts/en/linux-decode.png) · [Lookup](charts/en/linux-lookup.png) · [Memory output](charts/en/linux-output.png) · [ext4 and tmpfs](charts/en/linux-files.png) |
| M4 baselines | [Typed Vec](charts/en/m4-decode.png) · [Document tree](charts/en/m4-tree.png) · [Lookup](charts/en/m4-plan.png) · [Save](charts/en/m4-save.png) · [Write concurrency](charts/en/m4-writers.png) |
| M4 thread scaling | [Decode](charts/en/m4-scale-decode.png) · [Lookup](charts/en/m4-scale-lookup.png) · [Clone and patch](charts/en/m4-scale-clone.png) · [Full rewrite](charts/en/m4-scale-rewrite.png) |

## Inline tables in Rule.rules

[Raw samples](m4-inline.txt) · [Fixture generator and driver](inline.py) · [Timed Rust code](../examples/inline.rs) · [Block boundaries](../src/inline.rs) · [Escape masks](../src/quoted.rs)

Shiori 0.3 decodes the array in `[Rule]` followed by `rules = [{ ... }, ...]`. Both generated files are exactly 64 MiB. The plain file has 624,206 rows. The escaped file has 534,939 longer rows, each with a quote, a backslash, a Unicode escape, a tab escape and the misleading substring `}, {#]` inside a string. Every row includes an integer, two string fields, a two-element port array and a boolean. Compare implementations within a file because row counts differ.

![Elapsed time and average CPU use for a contiguous Vec on one, four and ten workers.](charts/en/m4-inline.png)

| Output and implementation | Plain, 1 / 4 / 10 workers (ms) | Escaped, 1 / 4 / 10 workers (ms) |
| --- | ---: | ---: |
| Shiori `Vec` | 48.136 / 13.916 / 8.920 | 71.085 / 34.245 / 17.129 |
| toml-spanner + Rayon `Vec` | 107.937 / 31.437 / 22.890 | 109.126 / 32.295 / 23.306 |
| toml-spanner, one document | 111.397 / — / — | 106.221 / — / — |
| toml + Serde, one document | 733.099 / — / — | 684.773 / — / — |
| Shiori FULL filter and count | 77.399 / 20.683 / 11.925 | 98.695 / 27.735 / 18.584 |
| Shiori STREAM filter and count | 49.225 / 22.509 / 13.658 | 73.280 / 30.248 / 21.488 |

**Scaling.** Ten workers reduced Shiori's `Vec` latency by a factor of 5.40 on plain input and 4.15 on escaped input, using 8.36 and 6.45 cores on average. The corresponding ratios against the ten-worker Rayon adapter were 2.57 and 1.36. With four workers the adapter won the escaped case by 1.95 ms. The two ten-worker Shiori processes peaked at 162.30 and 180.73 MiB RSS, versus 757.22 and 737.73 MiB for the adapter. These figures include the locked input and all live result storage.

**Comparable work.** All four decoders return a contiguous vector of the same Rust row type in source order. The timed operation includes UTF-8 validation, allocation, merging and dropping results. Shiori borrows unescaped patterns and owns escaped `Cow<str>` values. [toml-spanner 1.0.3](https://docs.rs/crate/toml-spanner/1.0.3/source/src/parser.rs) can lend strings from an arena. Its parallel adapter knows the fixture has one row per line. It cuts near each 256 KiB boundary, copies each chunk into a standalone document with a header and closing bracket, and keeps every document and arena alive until the merged vector is consumed. Its time includes these copies. The single-document measurement uses the original buffer. The adapter's shortcut is unsafe for arbitrary multiline TOML. The untimed verification checks every field and the order against `toml` 1.2.3 + Serde for both vector implementations, the adapter and the two Shiori callback inputs.

![Filtering latency and peak RSS for locked memory and a warm file at three thread counts.](charts/en/m4-inline-count.png)

**Counting without a vector.** Filtering for active rules with `action = "allow"` found 332,909 and 285,301 matches. At ten workers, FULL used 9.53 and 8.76 cores. STREAM used 9.26 and 8.57 cores, with 19.05 and 19.16 MiB peak RSS. A slice checks the array end and surrounding metadata before running callbacks. That extra scan can make a single-worker slice slower than a single-worker stream, which decodes as it reads and checks the suffix at the end. Both delivered zero rows through the general parser.

**Timing.** Apple M4, ten CPU cores, 16 GiB RAM, Rust 1.95.0 release build. All in-memory methods read into anonymous memory and lock the input before warm-up. Lock failure aborts the run. STREAM reopens a warm file for every call and overlaps decoding with reads in two 8 MiB windows. Three fresh processes per parallel configuration each make one warm-up and seven timed calls in a rotating schedule. Charts show the median of process medians, CPU time divided by wall time for the matching call, and peak RSS for that process. The two whole-document reference runs each use a single process, one warm-up and three timed calls.

**How boundaries work.** [TOML 1.1](https://toml.io/en/v1.1.0#inline-table) permits multiline inline tables. A newline, comma or brace alone cannot establish a cut. As in [Pison](https://www.vldb.org/pvldb/vol14/p694-zhao.pdf), an uncertain starting state must be verified across chunks. For a typed array Shiori speculatively decodes blocks and accepts each one only where its preceding block actually ended. Misaligned blocks are re-read by the same decoder. Ordered and parallel consumers establish cuts before running user code. No worker waits at a barrier per row. Locating the target in its prefix, reconciling boundaries and gathering a contiguous result still require serial work.

[simdjson](https://arxiv.org/abs/1902.08318) and [cuJSON](https://github.com/AutomataLab/cuJSON) motivated local quote and escape masks. Each 16-byte group carries one escape bit. Intersecting shifted quote masks finds multiline delimiters. Lookup tables cover short escapes and hex digits. Unicode range checks, invalid input and line continuations still need control flow. [Mison](https://www.microsoft.com/en-us/research/wp-content/uploads/2017/05/mison-vldb17.pdf) uses field prediction. Here the derive macro predicts declaration order at compile time, then dispatches remaining fields by name.

Run from the repository root on macOS or Linux with permission to lock 64 MiB. Omit `SHIORI_MLOCK` to measure unlocked input. The Python driver generates temporary fixtures locally.

```sh
cargo build --release --example inline --locked
SHIORI_MLOCK=1 python3 -B benchmarks/inline.py
```

The remaining sections report earlier releases and use different fixtures.

## Decode, filter and count

[Raw samples by process](m4-rows.txt) · [Driver](rows.py) · [Row consumers](../examples/consumption/mod.rs) · [toml-spanner adapter](../examples/spanner/mod.rs)

The task is to count records with `active = true` and `tags[0] == "team"`. A separate whole-file Serde parse found 125,765 matches among 627,991 records. Every timed call must agree. Each implementation decodes the seven fields of the same record type, ignores file metadata and returns one count. The in-memory test starts with resident bytes. STREAM reopens the file and reads through an 8 MiB window on each call. The OS file cache is warm and pages are unlocked.

![Latency and peak memory for six ways to count matching records in memory and from a stream.](charts/en/m4-rows.png)

With ten workers, local reduction took **9.542 ms** from memory and **13.747 ms** from a stream. The latter peaked at 19.28 MiB RSS, compared with 33.77 MiB for the manual loop. The three STREAM process medians ranged from 13.306 to 14.306 ms. Ordered callbacks took 14.618 ms, including file reads. The ten-thread reduction used 9.03 cores on average from memory and 7.65 with streaming. Relative to one worker, that is 5.66× and 4.45× speedup respectively.

The manual `Vec` loop uses the same 0.2 decoder and merges the decoded blocks before counting. Its STREAM run uses the original `shiori-edit` 0.1.0 batch reader. This compares two ways of consuming rows within one build. `Chunks` keeps those blocks and counts in a second Rayon pass. The toml-spanner adapter uses its native derive, splits on the fixture's unambiguous headers and drops each block's arena as soon as the worker returns its subtotal. The `par_for_each` example increments a shared atomic counter on each match. That synchronization cost belongs to this particular callback. For a count, local accumulators avoid contention.

The hand-tuned Chunks and toml-spanner STREAM baselines can split an 8 MiB buffer on literal headers in this fixture. That shortcut cannot handle false headers inside multiline strings. The row API checks candidate boundaries and alternates between two windows so it can read ahead during decoding.

![Latency, speedup and average cores for the reduction on one, four and ten threads.](charts/en/m4-scale-rows.png)

On Apple M4, each configuration uses three fresh processes in rotating order, with one warm-up and nine timed calls per process. Charts show the median of the process medians, plus peak RSS and CPU time divided by wall time from the corresponding process. The block target is 256 KiB. The new stream can subdivide further to keep workers busy. The earlier decoding runs below measure different outputs and omit the filter.

After generating the dense fixture, run the following from the repository root.

```sh
cargo build --release --locked --example throughput
python3 benchmarks/rows.py
```

## Escape-heavy strings

[Raw samples](m4-escapes.txt) · [Synthetic input and consumers](../examples/shapes.rs) · [Mask and decoder](../src/quoted.rs)

![Ten threads decode escaped strings. The ordered bitmap decoder takes 3.41 ms, the same callback using the general parser takes 29.57 ms and fixed-width toml-spanner takes 2.72 ms.](charts/en/m4-escapes.png)

The in-memory input repeats one 54-byte record 194,180 times, totaling 10,485,720 bytes. Each string contains UTF-8 text, escaped whitespace, a quote, a backslash and two-, four- and eight-digit hex escapes. All five methods returned a total of 3,495,240 decoded bytes, matching an untimed whole-document Serde parse. Each of three processes warms up once per method and thread count, then times seven calls. The chart uses the median of those process medians and the CPU/wall ratio of the corresponding sample.

With ten workers the bitmap path spent 3.411 ms decoding into owned strings, mapping to byte lengths and adding in order. With `#[parallel(serde)]` the same callback took 29.571 ms. The two paths sent 0 and 194,180 records respectively to the general parser. The 8.67× ratio measures the cost of forcing the general grammar for every record in this workload. It does not measure a whole-file Serde parse.

The fastest adapter here was toml-spanner at 2.720 ms. It uses the known width to hand Rayon whole records in roughly 256 KiB groups. It borrows decoded strings from local arenas and returns partial sums. Shiori discovers boundaries and uses an owned `String` per row. Its local reduction took 3.490 ms and collecting a full `Vec` took 5.090 ms. This highly repetitive input isolates string handling. It cannot predict performance on arbitrary mixed files.

Run `cargo run --release --locked --example shapes -- escaped` three times to reproduce the experiment. No external file is required. Earlier experiments below used different workloads and the older batch reader.

## Matched file loading

[STREAM, FULL and preloaded input](modes.md) · [Raw process results](modes-netcup.txt) · [Driver](modes.py)

Reading the same file and producing a contiguous Vec with four threads took 82.29 ms with Shiori FULL and 239.58 ms with a Rayon adapter for toml-spanner. Locating 62 values by ordinal took 33.10 ms on the first STREAM query, 0.74 ms with the same editor's index and 50.89 ms with FULL including loading. The sections below report earlier independent runs.

## Linux locked memory and filesystems

[netcup results and reproduction](linux.md) · [Raw data](netcup.txt) · [Driver](linux.py)

Separate experiments on a four-vCPU VM measured decoding, sparse lookup, output to memory and output to ext4 and tmpfs with locked source pages. With input already resident, a contiguous Vec took 66.97 ms with Shiori and 297.32 ms with chunked toml-spanner on four threads. For known offsets, going from one to four threads made complete output in memory 1.92× faster. Median time for a full ext4 save barely changed.

## Apple M4

[Matched baselines](m4-strong.txt) · [First cross-language run](m4-compare.txt) · [Initial block sizes and layouts](m4.txt)

The Apple M4 has four performance and six efficiency cores. The machine had 16 GiB RAM, macOS 26.5.2 and an external APFS SSD on USB. We used Rust 1.95.0 release and Apple Clang 21 with C++20 and `-O3 -march=native -DNDEBUG`. The OS scheduled workers without affinity settings. All implementations read the same 104,857,600-byte fixture. It contains 627,991 table rows with consistent field order and ASCII strings, a favorable case for typed decoding. Other layouts, processors and storage can behave differently.

Each configuration used a separate process and one warm-up. Tables report median wall time including result destruction. Average cores are the process's user and system CPU time divided by wall time for the median run. This measure includes scheduling and system calls. A value below one often indicates waiting. It cannot distinguish core types or measure memory bandwidth. Peak RSS from macOS `/usr/bin/time -l` includes the input, output, workers and allocator. File tests kept the OS cache in its normal state.

## Matched baselines

[Measurements and misleading header probe](m4-strong.txt) · [Where time goes](optimization.md) · [Driver](compare.sh)

Bars start at zero and show median latency in milliseconds. Shorter is faster. Each lookup and save chart shows the four selective methods in detail, then all seven methods on a common scale. The [writer comparison](charts/en/m4-writers.png) uses known offsets and reports P90 separately.

Run `./benchmarks/compare.sh strong`. Compare methods within the same task. The suite measures typed output, lookup with patch planning and lookup with saving separately. A single synthetic fixture cannot establish an overall TOML ranking.

### Contiguous typed output at equal thread counts

![Apple M4, typed Vec from 100 MiB in memory. At ten threads Shiori takes 16.88 ms and partitioned toml-spanner takes 42.95 ms.](charts/en/m4-decode.png)

The [Rayon adapter](../examples/spanner/mod.rs) uses [toml-spanner 1.0.3's own derives](https://docs.rs/toml-spanner/1.0.3/toml_spanner/). The benchmark supplies the partitioning and assumes unambiguous headers in this fixture. Each worker's block owns an arena that lives until the combined result has been consumed. Both methods target 256 KiB blocks, start with resident bytes, validate UTF-8 with simdutf8 and include merging and dropping results. Before timing, we checked the metadata and every field of all 627,991 records against Serde.

| Implementation | Threads | Median ms | Avg. cores | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori | 1 | 80.943 | 1.00 | 240.44 |
| toml-spanner chunked | 1 | 213.485 | 1.00 | 671.77 |
| Shiori | 4 | 24.001 | 3.71 | 254.86 |
| toml-spanner chunked | 4 | 70.019 | 3.50 | 714.42 |
| Shiori | 10 | 16.884 | 7.06 | 244.09 |
| toml-spanner chunked | 10 | 42.947 | 7.95 | 699.56 |
| toml-spanner whole | 1 | 335.475 | 1.00 | 828.41 |

On ten threads Shiori was 2.54× as fast as the partitioned adapter and processed 5.78 GiB/s. Three process medians ranged from 16.06 to 17.81 ms for Shiori and 42.05 to 50.68 ms for toml-spanner. Shiori constructs typed rows directly. The generic tree experiment below favors single-threaded toml-spanner.

### Locate and patch by ordinal and key

![Lookup and patch planning for 62 names on M4. Shiori takes 10.74 ms. The two faster fixed-layout searches fail the multiline header test.](charts/en/m4-plan.png)

An [independent script](workload.py) prepares a query file containing only zero-based row numbers and replacement strings. A separate reference holds 62 byte ranges for checking results after timing. Every program starts by opening the file without an index and must find the `name` in each requested `[[record]]`. Lookup ends at patch planning. The save column repeats the full task including cloning, parallel writes of 852 bytes, closing and atomic rename. The script checks all replacements and all unmodified spans.

| Implementation | Lookup ms | Lookup cores | Lookup RSS MiB | With save ms | With save RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shiori paths, 10 threads | 10.740 | 7.87 | 4.80 | 38.907 | 5.44 |
| toml_parser lexer + selected rows, 10 threads | 20.211 | 9.46 | 16.08 | 50.797 | 17.48 |
| Rust memmem + selected rows, 10 threads | 3.489 | 8.02 | 17.95 | 32.703 | 19.38 |
| C++ mmap + GCD literal search | 3.956 | 7.38 | 108.03 | 28.456 | 108.06 |
| toml-spanner whole | 355.316 | 0.98 | 1029.56 | 337.597 | 828.66 |
| C++ toml++ whole | 821.347 | 1.00 | 975.56 | 862.259 | 975.73 |
| toml_edit whole | 2650.524 | 0.84 | 2960.31 | 3072.196 | 3305.91 |

![Lookup and save on APFS. The four selective methods are shown in detail and on the same scale as three full parsers.](charts/en/m4-save.png)

- [Rust implementations](../examples/locate.rs) share the editor's loader, planner and save backend. Shiori uses `Editor::batch` with the same path resolution as `Document::batch_write`. Each round saves to another file to keep the input unchanged. The editor assumes valid TOML and preserves original spelling.
- The selective Rust baselines index headers in 512 KiB blocks with the [toml_parser lexer](https://docs.rs/toml_parser/latest/toml_parser/) or `memchr::memmem`, then use toml-spanner on the 62 matching records. Both assume consistent headers, newlines and safe candidate cuts. The lexer can skip strings inside a block. Literal search also requires that strings contain no matching header.
- The [C++ baseline](baseline.cpp) uses `mmap` and GCD to search for literal headers and single-line names. [toml++ 3.5.2](https://github.com/marzer/tomlplusplus/releases/tag/v3.5.2) locates syntax nodes and makes one forward pass to turn line and column locations into ASCII byte offsets. Both save with `clonefile`, GCD, parallel `pwrite` and rename.
- Full parsers check more syntax. Rust uses the source spans from toml-spanner and [toml_edit 0.25.22](https://docs.rs/toml_edit/latest/toml_edit/) to preserve formatting. Both and toml++ parse on one thread. In the logs `t=10` is Rust's available pool size and `t=auto` is system scheduling. All three can write concurrently.
- An [untimed test](probe.py) embeds a `[[record]]` line and a fake name of the right length in a multiline string before two requested rows. Both literal searches select the preceding row. Checking replacement lengths alone misses the error. Shiori, the lexer and all three full parsers return the expected spans.

Each process warmed up once. Chunked decoding and the four selective methods ran 11 timed rounds, whole-file toml-spanner and toml++ ran seven, and toml_edit ran five. Ten-thread chunked decoders, Shiori paths, the two selective Rust baselines and GCD search ran in alternating order across three processes each. Tables show the median of process medians and the associated CPU and RSS. Other configurations used one process. Saves and lookups ran independently, so their difference cannot isolate write time. USB SSD save medians were 34.83, 43.22 and 38.91 ms for Shiori and 27.22, 28.46 and 38.39 ms for C++ literal search. These runs omitted `fsync`.

In the [previous run](m4-strong-first.txt), Shiori took 12.088 ms for lookup and 68.663 ms including save. Between runs we adjusted the toml-spanner adapter to handle the padded fixture with 814 rows and a long trailing comment. Both fixtures matched Serde field by field. The editor stayed unchanged.

## Initial in-memory parse

![Shiori chunked decoding on M4 drops from 76.90 ms on one thread to 11.95 ms on ten.](charts/en/m4-scale-decode.png)

We loaded the full input and initialized the pool before timing. Timings include UTF-8 handling, decoding, construction and destruction. Shiori targeted 256 KiB and produced 399 blocks on the dense fixture. Generated decoders ran 11 rounds, Shiori's chunked Serde and tree paths ran seven, and other methods ran five.

| Typed output | Threads | Latency ms | Avg. cores | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori chunked | 1 | 76.895 | 1.00 | 172.77 |
| Shiori chunked | 2 | 39.573 | 1.99 | 172.78 |
| Shiori chunked | 4 | 20.298 | 3.95 | 173.95 |
| Shiori chunked | 6 | 16.042 | 5.94 | 175.98 |
| Shiori chunked | 8 | 13.589 | 7.86 | 176.08 |
| Shiori chunked | 10 | 11.954 | 9.42 | 176.23 |
| Shiori contiguous Vec | 1 | 78.643 | 1.00 | 239.86 |
| Shiori contiguous Vec | 10 | 13.925 | 8.30 | 246.23 |
| Shiori chunked Serde | 10 | 160.726 | 9.17 | 275.69 |
| toml-spanner 1.0.3 native derive Vec | 1 | 314.954 | 1.00 | 828.44 |
| toml 1.2.3 whole Serde Vec | 1 | 1358.525 | 0.86 | 2557.88 |

The ten-thread chunked path achieved 6.43× speedup and 8.17 GiB/s. All four typed implementations borrowed strings. We compared metadata and every field with a complete Serde parse before timing. A contiguous Vec requires merging blocks. toml-spanner parses into an arena before mapping to the equivalent native struct and date types.

![Full document tree latency and peak RSS. Single-threaded toml-spanner is fastest at 292.07 ms.](charts/en/m4-tree.png)

| Generic document tree | Threads | Latency ms | Avg. cores | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori Table | 1 | 986.065 | 1.00 | 748.05 |
| Shiori Table | 10 | 378.255 | 4.48 | 822.98 |
| [toml-spanner](https://docs.rs/crate/toml-spanner/1.0.3) | 1 | 292.070 | 1.00 | 828.42 |
| C++ [toml++ 3.5.2](https://github.com/marzer/tomlplusplus/releases/tag/v3.5.2) | 1 | 748.746 | 1.00 | 975.61 |

Only an explicit request builds a generic tree. Each library uses its own representation and allocator strategy. toml-spanner was fastest here. Shiori skips transient span conversions for the generic tree and preserves absolute spans for user-defined Serde types.

## Initial file editing

![APFS clone and patch falls from 81.58 ms on one thread to 25.40 ms on ten.](charts/en/m4-scale-clone.png)

The test replaces every 10,000th name with a string of the same length, totaling 62 edits and 852 bytes. Each method opens the source, stages a file on the same filesystem and renames it without `fsync`. A Python script checks all edited and untouched spans after timing. Known-offset methods receive the same original ranges. Lookup methods must find and confirm them.

| Known offsets | Threads | Latency ms | Avg. cores | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori clone and patch | 1 | 81.575 | 0.08 | 2.12 |
| Shiori clone and patch | 4 | 35.767 | 0.17 | 2.20 |
| Shiori clone and patch | 10 | 25.399 | 0.32 | 2.47 |
| C++ clonefile + pwrite | 1 | 56.038 | 0.12 | 1.41 |
| C++ clonefile + GCD parallel pwrite | System | 29.321 | 0.23 | 1.66 |
| Shiori forced full rewrite | 1 | 2465.694 | 0.01 | 2.53 |
| Shiori forced full rewrite | 10 | 1869.045 | 0.04 | 8.83 |
| C++ mmap + writev full rewrite | 1 | 1712.505 | 0.02 | 101.41 |

![Full rewrite on the USB drive takes 2465.69 ms on one thread and 1869.05 ms on ten.](charts/en/m4-scale-rewrite.png)

These clone results come from the second run, which added GCD. Clone methods ran 11 rounds. Shiori on ten threads and single-threaded C++ took 33.302 and 75.432 ms in the first run. Storage varied too much to infer a stable advantage between parallel methods. Cloning writes 852 bytes explicitly, with additional APFS block and metadata operations. Full rewrites ran five rounds with 512 KiB Shiori blocks. Single-threaded C++ was faster on this drive. Shiori gained 1.32× going from one thread to ten and used little CPU.

| Locate and save | Threads | Latency ms | Avg. cores | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori scan and patch | 4 | 208.210 | 0.95 | 2.55 |
| Shiori scan and full rewrite | 4 | 2507.862 | 0.10 | 4.61 |
| toml-spanner parse and write slices | 1 | 2417.897 | 0.14 | 828.06 |
| toml_edit 0.25.22 parse and write slices | 1 | 5294.487 | 0.45 | 2541.31 |

This earlier Shiori path locates values sequentially with a lexical scan before writing in parallel. The Rust baselines parse the full document and write original slices based on their source positions, with more complete syntax checks. Differential saves ran seven rounds, full output five and toml_edit three. Shiori full-output times before and after adding line tracking were 2087.675 and 2507.862 ms. Storage variation can affect the ranking.

A separate dense rewrite changed all 627,991 names without changing lengths. Single-threaded `rewrite_to` took 2472.993 ms over five rounds, averaged 0.12 cores and peaked at 2.58 MiB RSS. It buffers one replacement and three 128 KiB windows. The logged `block` setting applies only to parallel save plans.

## Batch lookup by logical path

![Shiori batch lookup in the M4 scaling run drops from 65.81 ms on one thread to 12.71 ms on ten.](charts/en/m4-scale-lookup.png)

[Raw batch results](m4-batch.txt) · [Driver](batch.sh)

Each query used `section("record").at(i).key("name")` for the same 62 targets, starting without an index or byte ranges. Timing includes opening the file, gathering commands, checking conflicts, lookup and planning. We checked positions against the independent reference after each round. Each configuration warmed up once and ran 11 timed rounds.

| Lookup threads | Median ms | Avg. cores | Peak RSS MiB |
| ---: | ---: | ---: | ---: |
| 1 | 65.809 | 0.94 | 3.00 |
| 2 | 33.216 | 1.90 | 3.25 |
| 4 | 22.176 | 3.46 | 3.86 |
| 6 | 16.171 | 5.05 | 4.45 |
| 8 | 16.031 | 5.55 | 4.91 |
| 10 | 12.707 | 6.93 | 5.28 |

This separate thread-scaling run achieved 5.18× on ten threads. The version under test checked complete boundaries for simple records in 128 KiB windows and skipped events for unselected fields. Complex blocks used the lexical scanner. The [earlier implementation](m4-batch-before.txt) took 38.821 ms on ten threads with the same script. A sequential `rewrite` scan took 203.655 ms. Including saves in a separate seven-round test, batch and sequential lookup took 44.324 and 211.759 ms in a ten-thread pool and explicitly wrote 852 bytes. Sequential lookup counted matching keys. The batch API counted table rows. Each row in this fixture had one name.

With one top-level array of tables, workers can choose cuts, count records and check lexical boundaries independently. The 200 blocks in this run produced global ordinals in one collection step, then the editor reread short spans near the targets. Saving depends on the completed lookup. Mixed tables and nested arrays of tables can use the general scanner. Run `./benchmarks/batch.sh` separately after generating the dense fixture. It needs no C++ toolchain.

## Optional indexes

Each process indexed the original once and used the index to edit the same 62 names into a separate file. Tables report the median across five processes. The line-number index retains only the selected assignments, one per 10,000 records.

| Index | Build ms | Hot lookup ns/op | Lookup and save ms | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| Header and key, 627,991 names | 202.333 | 21.00 | 34.931 | 18.39 |
| Line number, 62 names | 192.580 | 6.23 | 32.794 | 2.42 |

Index construction includes opening the file, finding assignments and filling the index. Hot lookup is the median of seven rounds, each repeating all 62 lookups 10,000 times and returning original byte ranges. It includes loop overhead. This tiny hot set cannot predict cold random-access latency. Saves ran 11 rounds and included reopening the file, querying the existing index and applying a four-thread differential save.

## Reproduce the results

```sh
./fixtures/generate.sh
./benchmarks/compare.sh
```

- Use Rust 1.95, curl, Node 24, Python 3 and a C++20 compiler. The macOS runs include peak RSS and APFS clone comparisons. Other POSIX systems can run the portable subset. We did not benchmark Windows. Allow several GiB of free memory for full parsers.
- The [fixture script](../fixtures/generate.sh) downloads the [SampleTestFiles generator](https://www.sampletestfiles.com/sample-files/toml/100mb/) and runs it with restricted filesystem access in Node. Its streaming branch creates 814 rows followed by padding comments. The dense variant raises the threshold from 32 to 128 MiB to produce the advertised 627,991 rows. Both synthetic fixtures are 100 MiB. The script keeps existing files of the same name.
- The [comparison driver](compare.sh) downloads the pinned toml++ header and builds the [C++ baseline](baseline.cpp) locally. Pass `strong`, `parse`, `edit`, `clone`, `index` or `dense` for one group. Outputs go in the build directory. Cloning requires a compatible filesystem shared by source and target. Check `cloned` in the logs. The matched clone-and-save comparison requires a macOS volume with cloning support. Other systems can measure lookup and decoding.
- Run the [Rust decoder](../examples/throughput.rs) and [editor](../examples/patch.rs) independently with `cargo build --release --examples` followed by `./benchmarks/run.sh` for block sizes, padded input, a 64 MiB array and roughly 61 MiB of ordinary tables.

## Regenerate the PNGs

Run `uv run --python 3.13 benchmarks/charts.py` from the repository root. The [plotting script](charts.py) reads the recorded timings and produces both language editions in `benchmarks/charts/` without rerunning the benchmarks. It uses the system fonts on macOS. On Debian, install `fonts-liberation2` and `fonts-noto-cjk`.
