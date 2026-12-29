**English** ｜ [中文](modes_zh.md)

# Compare Shiori and the baselines with matched input loading

[Per-process results](modes-netcup.txt) · [Driver](modes.py) · [File API](../edit/README.md)

We retested the same dense 100 MiB file with 627,991 records on a four-vCPU netcup VM. Each file round starts by opening the file. The parent locks its cache pages before timing. The resident runs load and lock the complete input in each process before timing. These measurements cover warm-cache costs. Cold-storage latency can differ substantially.

Choose FULL for a complete Vec that can keep borrowing from the source. Start with the default STREAM to consume rows in batches or edit only a few values. Reuse the same `Document` or `Editor` to keep the sparse index across lookups.

## How the earlier tests loaded their input

| Comparison | Input handling | What it measures |
| --- | --- | --- |
| [Shiori and toml-spanner typed decoding](../examples/throughput.rs) | Both called `fs::read` before timing and decoded from a complete byte slice | Parse, merge and destruction costs with resident input |
| [Partitioned toml-spanner](../examples/spanner/mod.rs) | The driver used Rayon to split the resident input and called [toml-spanner 1.0.3's parse](https://docs.rs/toml-spanner/1.0.3/toml_spanner/fn.parse.html) with a separate arena per block | Parallel decoding into a contiguous Vec with predictable headers. The adapter supplies the loading policy |
| [Selective Rust lookup](../examples/locate.rs) | Shiori, toml_parser and memmem used positional reads. The latter two used roughly 512 KiB blocks and retained every row's position | Combined scanning, index density and hit handling. The memmem baseline also moves bytes |
| [Full-document lookup](../examples/locate.rs) | Both toml-spanner and toml_edit loaded all the bytes and built a tree | Retrieving value spans when a full parse is required |
| [C++ literal search and toml++ lookup](baseline.cpp) | Both mapped the whole file with `mmap` and worked with views. The new `raw-full` mode explicitly reads the whole file | Mapping can avoid copying into a separate input buffer, with different costs from a sequential full read |

The Rust memmem and C++ search programs assume fixed formatting. They cannot establish a speed limit for general TOML parsers. All methods found the targets on this fixture. In a [valid multiline string containing a header-shaped line](probe.py), both literal searches selected the preceding record. Shiori and the lexer found the intended row.

## Read and decode

![100 MiB file decode. With four threads, FULL takes 82.29 ms with Shiori and 239.58 ms with partitioned toml-spanner. STREAM consumes each batch separately.](charts/en/modes-decode.png)

Both FULL runs open the same file with `Editor::open_with_mode(path, FULL)` and produce one contiguous Vec. Times include UTF-8 processing, decoding, merging and destruction. Both target 256 KiB blocks. STREAM uses an 8 MiB input window, decodes within each batch in parallel and drops its Vec after consumption. Its output has a different lifetime, so compare the two FULL rows for equivalent output.

| Method | 1 thread (ms) | 4 threads (ms) | 4 threads, range of process medians (ms) | 4 threads, peak MiB |
| --- | ---: | ---: | ---: | ---: |
| Shiori FULL | 177.20 | 82.29 | 80.40–85.76 | 236.90 |
| Partitioned toml-spanner FULL | 602.55 | 239.58 | 220.71–243.13 | 569.84 |
| Shiori STREAM, batch consumption | 237.44 | 82.01 | 78.02–100.51 | 25.60 |

Shiori FULL was **2.91× as fast** as partitioned toml-spanner FULL on four threads. The memory column shows the median of process peaks. The highest STREAM peak across the three processes was 37.00 MiB. STREAM also checks boundaries between batches and took longer on one thread. The four-thread latency ranges for the two Shiori modes overlap.

## First lookup of 62 values

![Four-thread lookup of 62 values. Shiori takes 50.89 ms with FULL, 33.10 ms with STREAM and 27.15 ms with preloaded input.](charts/en/modes-lookup-4.png)

Programs receive only row numbers and replacement strings. An [independent script](workload.py) keeps the original byte offsets. Each round creates an index, locates targets and plans patches, excluding output. The table shows four-thread timings in milliseconds.

| Implementation | FULL incl. load | STREAM incl. reads | Resident | FULL peak MiB | STREAM peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shiori | 50.89 | 33.10 | 27.15 | 102.63 | 6.33 |
| toml_parser lexer + selected rows | 93.51 | 70.27 | 66.64 | 105.38 | 9.34 |
| Rust memmem + selected rows | 27.69 | 7.64 | 3.62 | 106.09 | 9.49 |
| C++ OpenMP literal search | 30.44 | — | 4.40 | 108.99 | — |

- All three Rust approaches use the same input adapter, planner and save backend. FULL loads the file once per round and lends slices to workers. The C++ FULL implementation uses a new buffer and `ifstream::read`. Its separate whole-file mapping took 8.56 ms. We leave the STREAM column empty for this method.
- With locked resident input, Shiori still took about 23.53 ms longer than memmem. Literal search retains a speed advantage without file loading. Shiori checks quotation, delimiters and structure at candidate cuts and can fall back to a lexical scan if a cut is ambiguous. We did not isolate the cost of each check.
- A full tree from single-threaded toml-spanner FULL took 1325.28 ms and peaked at 704.29 MiB. This task has a different output from typed decoding.
- A file run locks kernel file pages and still performs reads. A resident run borrows the locked process buffer. Subtracting these independently measured columns cannot isolate copy time.

### Single-thread lookup on the same input

![Single-thread lookup of 62 values. Shiori takes 117.94 ms with FULL, 97.22 ms with STREAM and 88.26 ms with preloaded input.](charts/en/modes-lookup-1.png)

### First and repeated STREAM lookups

A task reads the interior and both header probes together. Neighboring tasks overlap by only 8 KiB and reuse working buffers. Each block initially keeps an offset every 16 rows. The merged index halves its density at 65,536 positions to bound retained memory.

| STREAM lookup | 1 thread (ms) | 4 threads (ms) | 4 threads, range of process medians (ms) |
| --- | ---: | ---: | ---: |
| Previous, first lookup | 108.46 | 33.66 | 29.11–38.71 |
| Current, first lookup | 97.22 | 33.10 | 28.11–37.54 |
| Reusing the same editor’s index | 0.84 | 0.74 | 0.72–0.99 |

The order of the old and new first-lookup times reversed across the two series. We saw no stable four-thread gain for a first lookup. The reuse test builds the index during warm-up, calls `clear()` and looks up ordinals and keys again. It includes rereading the selected ranges and planning patches. Saving and offset adjustment are excluded.

After a real `Document` commit, variable-length replacements of existing values can shift header positions according to preserved output segments. Inserting a key or detecting an external replacement discards the index. [Multi-round tests](../edit/tests/modes.rs) compare with a fresh plan in every round and exercise new ordinals with the same index.

## Locate and save

![Four-thread lookup and save on ext4. Shiori takes 188.43 ms with FULL and 169.80 ms with STREAM.](charts/en/modes-save.png)

All three Rust approaches use `Plan::save`. Timing starts at source open and ends after the staged file has been renamed. The 62 replacements total 852 bytes. File cloning was unavailable on this ext4 volume. Every run wrote the complete 100 MiB without `fsync`. Each configuration used one four-thread process with a warm-up and five timed rounds. Verification of preserved bytes and replacements ran separately. Treat these numbers as a filesystem comparison.

| Method | FULL ms | STREAM ms |
| --- | ---: | ---: |
| Shiori | 188.43 | 169.80 |
| toml_parser lexer + selected rows | 239.20 | 211.31 |
| Rust memmem + selected rows | 145.76 | 124.38 |

## Statistics and reproduction

We used the [locked-memory setup](linux.md), Rust 1.95.0 release, GCC 12.2.0 and x86-64-v3. A lock failure aborts the run. Each decode configuration ran in three independent processes. Lookup used two series of three processes each, rotating the order of methods and thread counts. Each process warmed up once. We measured seven rounds for decoding, nine for selective lookup and three for whole-tree lookup. Latency is the median of the process medians. Memory is the median of each executable's Linux VmHWM, including the allocator, workers, input, output and warm-up.

Some short C++ samples reported CPU-to-wall ratios above four, even after switching to a process CPU clock in the second series. We retain both series and compare monotonic wall time and memory. We avoid inferring core use from those short samples. Decoded records were checked field by field against a complete Serde reference on the M4 and a windowed Serde reference on netcup.

Follow the [Linux build instructions](linux.md) for the fixture, Rust examples and the C++ driver with OpenMP. To include the prior version, pass `--previous PATH` with the old `locate` executable. The commands below work with the current version alone.

```sh
src=fixtures/local/records-100m.toml
python3 -B benchmarks/modes.py "$src" --decode --rounds 7
python3 -B benchmarks/modes.py "$src" --rounds 9
python3 -B benchmarks/modes.py "$src" --rounds 9
python3 -B benchmarks/modes.py "$src" --save --threads 4 --rounds 5 --repeats 1
```

In the [raw logs](modes-netcup.txt), `batch` means Shiori, `lex` is the lexer and `raw` is C++. Rust `-plan` uses STREAM and C++ `raw-plan` uses mmap. `-memory` preloads and locks the input, `-full` loads it anew in each round and `-reuse` measures a warm index. For saves, `-save` uses STREAM and `-full-save` uses FULL.
