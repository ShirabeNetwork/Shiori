**English** ｜ [中文](linux_zh.md)

# Locked-memory benchmarks on netcup

[Raw process results](netcup.txt) · [Driver](linux.py) · [M4 and APFS comparison](README.md)

The 100 MiB TOML file contains 627,991 `[[record]]` entries. With the input locked in memory, one to four threads gave a **2.96×** speedup for Shiori chunked decoding, **2.70×** for a contiguous Vec, **3.29×** for sparse lookup and **1.92×** for rendering a complete output in memory. Median ext4 time for writing a full file from known patch positions barely changed.

## In-memory algorithms

Each process loads and locks the input and starts its worker pool before timing. Timings include scheduling, parallel work, allocating and freeing temporary data, and constructing and dropping the decoded result. Opening the file, the initial read, locking, pool creation and external correctness checks happen outside the timed interval.

Each configuration ran in three independent processes in rotating order. Each process warmed up once and ran 11 timed rounds. All latencies are medians of the three process medians, in milliseconds. Core usage is process CPU time divided by wall time for the corresponding run. Speedup divides one-thread latency by four-thread latency for the same method. Efficiency divides that speedup by four.

### Decode every field

![Decode latency with locked input on one, two and four threads. At four threads Shiori takes 66.97 ms for a contiguous Vec and 49.69 ms for Chunks.](charts/en/linux-decode.png)

| Method and output | 1 thread | 2 threads | 4 threads | Avg. cores at 4 threads | Speedup | Efficiency |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori contiguous Vec | 180.523 | 110.420 | 66.971 | 3.06 | 2.70× | 67% |
| toml-spanner partitioned to Vec | 652.340 | 417.161 | 297.323 | 3.22 | 2.19× | 55% |
| Shiori Chunks | 147.298 | 94.283 | 49.692 | 3.58 | 2.96× | 74% |

The [decoder](../examples/throughput.rs) and [Rayon adapter for toml-spanner 1.0.3](../examples/spanner/mod.rs) target 256 KiB blocks, borrow strings and preserve source order. Both Vec paths include UTF-8 processing and merging. The adapter relies on this fixture's predictable LF-delimited headers. Shiori decoded 399 blocks directly. The four-thread Vec latency ratio was 4.44×. Chunks supports block-by-block consumption without a final merge.

Four-thread Vec process medians ranged from 62.435 to 70.249 ms for Shiori and from 230.555 to 417.869 ms for toml-spanner. Individual rounds varied more. In one Shiori process they ranged from 59.814 to 130.080 ms. Variation persists with locked input. We did not isolate VM scheduling, memory bandwidth, allocation or synchronization costs.

### Locate 62 values by path

![Sparse lookup in locked memory. Shiori falls from 83.68 ms on one thread to 25.41 ms on four.](charts/en/linux-lookup.png)

Each program receives record ordinals and new names, with no prebuilt index. Timing ends when the patch plan is ready. Each implementation can read its scan windows directly from the borrowed input. An [independent script](workload.py) checks the selected byte ranges.

| Method | 1 thread | 2 threads | 4 threads | Avg. cores at 4 threads | Speedup | Efficiency |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori batch lookup | 83.682 | 44.464 | 25.414 | 3.66 | 3.29× | 82% |
| toml_parser lexer + selected rows | 246.984 | 117.199 | 62.349 | 3.95 | 3.96× | 99% |
| Rust memmem + selected rows | 8.289 | 5.116 | 3.225 | 3.58 | 2.57× | 64% |
| C++ OpenMP literal search | 10.523 | 8.100 | 4.513 | 3.81 | 2.33× | 58% |

[Shiori lookup](../edit/src/batch/parallel.rs) checks lexical boundaries at candidate cuts, falls back on ambiguity and assumes valid input. The [Rust baselines](../examples/locate.rs) rely on fixed header spelling and cut points and use toml-spanner to parse matching rows. [C++](baseline.cpp) looks for literal headers and a fixed key and value layout. Shiori took about 41% of the lexer's time with four threads. Both faster literal searches picked the preceding row in the [multiline string test](probe.py). Shiori and the lexer found the correct record. Literal search results apply only where the layout is guaranteed.

### Render the full output with known offsets

![Rendering 100 MiB into memory on four threads takes 4.02 ms for direct output and 4.93 ms for copy and patch.](charts/en/linux-output.png)

| Method | 1 thread | 2 threads | 4 threads | Avg. cores at 4 threads | Speedup | Efficiency |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shiori direct from plan | 7.722 | 6.013 | 4.017 | 3.79 | 1.92× | 48% |
| Rayon parallel copy and patch | 8.151 | 6.119 | 4.932 | 3.00 | 1.65× | 41% |

The [output driver](../examples/render.rs) sets up 62 equal-length edits and locks both the input and a separate 100 MiB destination. Both implementations fill the entire output in 512 KiB blocks per round. Preserved spans and replacements are checked afterward. The baseline copies in parallel and then overwrites 852 bytes at known offsets. Shiori's `Plan::write_into` also handles shifted and variable-length spans. Four-thread process medians overlap at 3.468–4.249 ms for Shiori and 3.605–5.409 ms for copy and patch. Nearly four busy cores yielded less than 4× speedup. This experiment cannot establish whether the machine reached its memory bandwidth limit.

## Filesystem comparison

![Full writes at known offsets with locked file cache. Extra workers improve tmpfs latency while ext4 latency changes little.](charts/en/linux-files.png)

The parent process used shared mappings to lock one input each on ext4 and tmpfs. Child processes still performed file operations. Each configuration warmed up once before 11 lookup or seven write rounds. Results are medians. Neither filesystem cloned the file. Saving includes staging in the destination directory, writing all 100 MiB and renaming. By default the editor skips `fsync`.

| Task | Threads | ext4 ms | tmpfs ms |
| --- | ---: | ---: | ---: |
| Shiori lookup | 1 | 106.420 | 99.544 |
| Shiori lookup | 2 | 54.073 | 55.833 |
| Shiori lookup | 4 | 32.261 | 29.996 |
| Shiori known offsets, full output | 1 | 136.206 | 80.307 |
| Shiori known offsets, full output | 2 | 135.612 | 62.513 |
| Shiori known offsets, full output | 4 | 136.775 | 57.820 |
| C++ mmap + writev known offsets, full output | 1 | 155.356 | 70.382 |
| Shiori lookup and save | 4 | 151.548 | 94.328 |
| Shiori lookup and save, sync before rename | 4 | 167.037 | — |

- Storage affected saves more than warm lookups. Four-thread ext4 lookup took 32.261 ms including reads, compared with 25.414 ms for borrowed memory. With known offsets, extra workers left ext4 latency largely unchanged while tmpfs fell from 80.307 to 57.820 ms. Tune write concurrency separately and look for ways to avoid repeated complete writes.
- On the [earlier M4 and external APFS drive](m4-compare.txt), forced full output took 2465.694 and 2373.226 ms with one and four threads, and C++ took 1712.505 ms. CPU, OS, cache and storage all changed, so the USB drive's individual effect is unknown. The APFS clone path explicitly wrote only 852 bytes and belongs in its own comparison.
- Default saves use the OS cache, so elapsed time cannot determine physical disk throughput. The sync variant called `sync_all` only on the file. See [Linux fsync](https://man7.org/linux/man-pages/man2/fsync.2.html) for the role of the parent directory. Independent timings cannot be subtracted to isolate stages.

## Environment and reproduction

netcup KVM, Debian 12, four vCPUs, about 8 GiB RAM, no guest swap and no CPU pinning. The guest reported AMD EPYC 9634 and a virtual block device. The physical storage and host paging behavior were unknown. Rust 1.95.0 release targeted x86-64-v3. The C++20 baseline used GCC 12.2.0.

Rust calls [mlockall(MCL_CURRENT)](https://man7.org/linux/man-pages/man2/mlock.2.html) before worker creation and reports `VmLck` in KiB. Later allocations remain outside that lock. C++ calls `mlock` on the input buffer and reports its size in KiB. A lock failure aborts the experiment. The filesystem driver locks 200 MiB of file pages in the parent. Check `ulimit -l` first. The limit here was 1,016,156 KiB. Locking ensures guest memory residency, while CPU cache state and scheduling can still change.

On the M4, `verify` checked the full `toml::from_slice` result. On netcup that reference exceeded the verification process's 2.8125 GiB virtual memory limit. We used `verify-windowed` with the same Serde implementation on roughly 4 MiB windows of complete rows. All candidates still received the original input. We checked the metadata and every field of all 627,991 rows outside the benchmarks.

Run the following from the repository root on Linux with x86-64-v3 support. The fixture generator needs Node 24. The benchmark build downloads a third-party header. To measure only the locked algorithms use `--suite memory`, or select `decode`, `locate` or `render`. File runs require a writable source directory on a different filesystem from `--tmpfs`.

```sh
./fixtures/generate.sh
mkdir -p target/benchdeps
curl -fsSL https://raw.githubusercontent.com/marzer/tomlplusplus/v3.5.2/toml.hpp -o target/benchdeps/toml.hpp
c++ -O3 -march=x86-64-v3 -std=c++20 -DNDEBUG -fopenmp -Itarget/benchdeps benchmarks/baseline.cpp -o target/benchdeps/baseline
RUSTFLAGS="-Ctarget-cpu=x86-64-v3" cargo build --locked --release --example throughput --example locate --example render --example patch
src=fixtures/local/records-100m.toml
SHIORI_MLOCK=1 target/release/examples/throughput "$src" verify-windowed 4
SHIORI_MLOCK=1 OMP_NUM_THREADS=4 OMP_DYNAMIC=FALSE python3 -B benchmarks/probe.py target/release/examples/locate target/benchdeps/baseline --memory
python3 -B benchmarks/linux.py "$src" --suite memory
python3 -B benchmarks/linux.py "$src" --suite files --tmpfs /dev/shm
```
