**English** ｜ [中文](optimization_zh.md)

# Where large TOML edits spend time

[Stage timings](m4-latency.txt) · [Baseline workloads](README.md)

These diagnostic runs used a dense 100 MiB file on the same Apple M4 with a USB APFS SSD. Each edit replaced 62 names totaling 852 bytes without changing their length. Temporary builds added timing points or changed one parameter. The library defaults stayed unchanged. Subtracting medians across experiments cannot isolate individual stages.

The [subsequent locked-memory experiment](linux.md) compares resident input, output to memory, tmpfs and ext4. Four-thread sparse lookup used 3.66 cores, while full ext4 output at known offsets used 1.46 cores. Raising the write thread count from one to four brought no speedup. Account for the filesystem and clone support when choosing write concurrency.

## A single batch of edits

![APFS save times from one to 32 writers. Sixteen workers have the lowest P90 and 32 the lowest median.](charts/en/m4-writers.png)

**Focus on writing and closing the file first.** In an open-to-commit experiment with ten threads, median lookup and planning took 11.512 ms, followed by a median 26.046 ms save. Across 31 saves, the median clone took only 0.085 ms. Retain the clone, staging and atomic replacement strategy.

A separate experiment timed saves with known offsets. We interleaved five independent processes per configuration. Each ran one warm-up and 11 timed rounds. The table shows medians and the 90th percentile in milliseconds, using the 50th sorted sample out of 55 for P90. Write time includes scheduling, extracting patches and positional writes. Close time measures releasing the output handle. The total includes creating a staging directory, setting permissions and length, and checking for source changes. The percentiles in separate columns do not add up to the total.

| Write threads | Clone | Write | Close | Rename | Median save | Save P90 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.079 | 66.517 | 3.486 | 0.681 | 72.892 | 109.702 |
| 2 | 0.078 | 49.527 | 6.300 | 0.673 | 58.961 | 78.277 |
| 4 | 0.079 | 34.030 | 5.445 | 0.686 | 43.091 | 62.877 |
| 6 | 0.078 | 26.332 | 12.348 | 0.696 | 38.516 | 96.989 |
| 10 | 0.078 | 23.417 | 12.338 | 0.694 | 36.705 | 54.536 |
| 16 | 0.078 | 19.185 | 12.221 | 0.698 | 35.215 | 45.312 |
| 32 | 0.076 | 21.918 | 11.994 | 0.692 | 33.087 | 48.691 |

- **Tune write concurrency independently.** Compare 10, 16 and 32 write tasks on different drives and patch distributions. Measure throughput, P90 and memory. Sixteen workers had the lowest P90 here and 32 had the lowest median. Both sample size and device differences limit generalization. Measure outstanding I/O directly. The number of Rayon threads alone cannot establish the device queue depth. See [fio's I/O depth notes](https://fio.readthedocs.io/en/latest/fio_doc.html#i-o-depth).
- **Compare clustered and evenly spaced edits** on the same filesystem. For neighboring small writes, measure how merging within one block changes syscall count, bytes copied and close latency. Patches in this fixture are about 1.6 MiB apart, so merging across untouched regions would increase output. The kernel cost behind the observed close times remains unclear.
- **Measure durability separately.** These tests omit `fsync`. Compare the default path, file sync, stronger platform-specific sync where required and the cost of handling the parent directory. See Apple's [fsync](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fsync.2.html) and [F_FULLFSYNC](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fcntl.2.html) documentation.

## First lookup and decoding

1. **Reduce instructions in the first scan.** The version measured retained one offset per 64 rows. Over 51 ten-thread rounds, the median time for scanning, collecting and selecting windows was 10.605 ms. Sequential rereads took 1.333 ms. Borrowing from [simdjson's two-stage design](https://arxiv.org/abs/1902.08318), detect newlines, quotes, escapes, brackets and comment markers in bulk within each block. Reserve detailed scanning for hits and ambiguous ranges. Keep processing local to avoid an extra file-wide index and barrier. Multiline strings, escapes and arrays spanning blocks need a fallback. Both literal baselines picked the preceding row in the [misleading header test](probe.py).
2. **Tune the index stride.** Reducing the stride from 64 to eight cut reread volume from 662,109 to 82,723 bytes. Median reread time fell from 1.333 to 0.227 ms. Median total planning times were 12.344 and 11.868 ms, with variation in the scanning stage as well. In five more interleaved series of 21 rounds each, a stride of eight and a full row index had medians of process medians of 10.334 and 10.398 ms. Median peak RSS values were 5.91 and 11.86 MiB. Choose the stride based on target density and the memory budget.
3. **Isolate the value of mapping.** Across six interleaved series, the medians of process medians were 10.763 ms for the default, 10.593 ms with reused read buffers and 9.525 ms with a resident first scan of simple rows. Median RSS was 5.20, 4.89 and 103.65 MiB respectively. The resident run loaded the file at warm-up and retained the original cut probes and rereads. It estimates the benefit of avoiding one copy. It does not measure actual mmap, page faults or cold input. The fast Rust memmem baseline also uses positional reads.
4. **Choose output according to the consumer.** Over 51 rounds, merging 70,334,992 bytes into a contiguous Vec took a median 1.858 ms. A decode including merge and drop took 15.250 ms. Use `Chunks` for consumers that can iterate by block. For a required contiguous result, benchmark preallocation and direct writes against the synchronization cost of calculating offsets.

## Repeated edits and changes in length

[Later measurements](modes.md) cover sparse index reuse, offset adjustment after scalar replacements and invalidation on external changes. The proposals below describe earlier options. Raw patches still cannot reuse an index across file versions.

- **Retain prior locations.** The [VS Code piece tree](https://code.visualstudio.com/blogs/2018/03/23/text-buffer-reimplementation) and [Zed SumTree](https://zed.dev/blog/zed-decoded-rope-sumtree) suggest keeping references to original spans and inserted text, with nodes counting bytes, newlines and table rows. Typed scalar replacements can update summaries locally. Accumulated subtree lengths track shifted positions. Discard a snapshot after an external replacement. If raw edits can change table scope or multiline state, rescan until the state converges or fall back to a complete scan. Compare paths and output against a fresh parse after every step in randomized edit sequences.
- **Defer full output.** A session could combine many edits and write once on commit. If recovering uncommitted changes matters, [SQLite's WAL and checkpoints](https://www.sqlite.org/wal.html) offer a reference. A log needs separate recovery and concurrency handling. Ordinary TOML readers see only the latest published file. For immediate visibility after each batch, keep atomic publication.
- **Choose a copy method for shifted spans.** The editor already skips unchanged offsets after cloning. A one-byte insertion at the start often shifts the whole suffix. For large, aligned spans on compatible Linux filesystems, evaluate [FICLONERANGE](https://man7.org/linux/man-pages/man2/ioctl_ficlonerange.2.html). Elsewhere compare [copy_file_range](https://man7.org/linux/man-pages/man2/copy_file_range.2.html), sequential vectored writes and block copying. Handle short copies and unsupported operations. Preserve the source without adding padding. These Linux approaches have yet to be benchmarked.

## What was timed

A temporary release build placed monotonic timers around `windows` and the following `scan_range` loop in [batch lookup](../edit/src/batch/locate.rs). Reread bytes are the sum of selected window lengths. In [file output](../edit/src/output.rs), the test timed cloning, `render`, `drop(file)` and renaming separately inside `save_checked`. The total ends after staging directory cleanup. Contiguous decoding recorded allocation and merge time inside [into_vec](../src/lib.rs). Timing adds a small overhead. All runs used warm-ups and independent checks of output or positions. The normal library path contains none of the temporary instrumentation.
