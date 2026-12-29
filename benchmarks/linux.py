"""Run locked-memory and filesystem benchmarks on Linux. See linux.md."""
import argparse
import ctypes
import mmap
import os
from contextlib import contextmanager
from pathlib import Path
import shutil
import subprocess
import tempfile

from workload import check_output, select


def measure(binary, *args, threads=1, lock=False):
    env = dict(os.environ, OMP_NUM_THREADS=str(threads), OMP_DYNAMIC="FALSE")
    env.pop("SHIORI_MLOCK", None)
    if lock:
        env["SHIORI_MLOCK"] = "1"
    result = subprocess.run([str(x) for x in (binary, *args)], env=env,
                            check=True, text=True, stdout=subprocess.PIPE)
    if lock and not result.stdout.startswith("locked_kib="):
        raise RuntimeError("benchmark did not report locked buffers")
    if threads > 1 and f" t={threads} " not in result.stdout:
        raise RuntimeError("unexpected worker count, build the C++ baseline with -fopenmp")
    print(result.stdout.strip().replace("\n", " "), flush=True)


def cases(config, methods):
    # Rotate both thread counts and method order between independent processes.
    for i in range(config.repeats):
        print(f"pass={i + 1}", flush=True)
        for t in rotate(config.threads, i):
            for mode in rotate(methods, i):
                yield t, mode


def rotate(items, i):
    n = i % len(items)
    return items[n:] + items[:n]


def memory(config, edits, queries, reference, dest):
    src, binary, n = config.source, config.bin, config.rounds
    if config.suite in ("all", "memory", "decode"):
        print("decode: locked input, borrowed typed output", flush=True)
        for t, mode in cases(config, ["vec", "spanner-split", "chunks"]):
            measure(binary / "throughput", src, mode, t, n, lock=True)
    if config.suite in ("all", "memory", "locate"):
        print("locate: locked input, queries without offsets", flush=True)
        for t, mode in cases(config, ["batch", "lex", "memmem", "raw-memory"]):
            if mode == "raw-memory":
                measure(config.cpp, src, mode, n, queries, dest, threads=t, lock=True)
            else:
                measure(binary / "locate", src, mode, t, n, "memory", queries, dest, lock=True)
            check_positions(edits, dest)
    if config.suite in ("all", "memory", "render"):
        print("render: locked input and output, known offsets", flush=True)
        for t, mode in cases(config, ["render", "copy-patch"]):
            measure(binary / "render", src, mode, t, n, reference, lock=True)


def check_positions(edits, dest):
    actual = [tuple(map(int, row.split())) for row in dest.read_text().splitlines()]
    if actual != edits:
        raise ValueError(f"incorrect positions in {dest}")
    dest.unlink()


@contextmanager
def pinned_file(source, directory, label):
    # Only map a private scratch copy writable. ACCESS_WRITE uses MAP_SHARED,
    # so child processes read the same file pages held by this parent.
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        path = Path(tmp) / "records.toml"
        shutil.copyfile(source, path)
        with path.open("r+b") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_WRITE) as pages:
            os.fsync(f.fileno())
            libc = ctypes.CDLL(None, use_errno=True)
            addr = ctypes.c_void_p(ctypes.addressof(ctypes.c_char.from_buffer(pages)))
            length = ctypes.c_size_t(len(pages))
            if libc.mlock(addr, length):
                err = ctypes.get_errno()
                raise OSError(err, os.strerror(err))
            print(f"{label} locked_file_bytes={len(pages)}", flush=True)
            # Closing the mapping also releases the lock on exception.
            yield path, path.parent / "out"


def files(config, edits, queries, reference):
    binary, n = config.bin, config.file_rounds
    if config.source.stat().st_dev == config.tmpfs.stat().st_dev:
        raise ValueError("the two scratch roots must use different filesystems")
    with pinned_file(config.source, config.source.parent, "disk") as disk, \
            pinned_file(config.source, config.tmpfs, "tmpfs") as ram:
        targets = [("disk", *disk), ("tmpfs", *ram)]
        for t in config.threads:
            for label, src, dest in targets:
                print(f"{label} lookup", flush=True)
                measure(binary / "locate", src, "batch", t, config.rounds, "plan", queries, dest)
                check_positions(edits, dest)
        # Limit the volume of full-file writes independently of CPU repetitions.
        for t in config.threads:
            for label, src, dest in targets:
                print(f"{label} known offsets", flush=True)
                measure(binary / "patch", src, "full", t, n, reference, dest)
                check_output(src, dest, reference)
                dest.unlink()
        for label, src, dest in targets:
            print(f"{label} known offsets", flush=True)
            measure(config.cpp, src, "mmap", n, reference, dest)
            check_output(src, dest, reference)
            dest.unlink()
            print(f"{label} lookup and save", flush=True)
            measure(binary / "patch", src, "batch", max(config.threads), n, reference, dest)
            check_output(src, dest, reference)
            dest.unlink()
        src, dest = disk
        print("disk lookup and save with file sync", flush=True)
        measure(binary / "patch", src, "batch-sync", max(config.threads), n, reference, dest)
        check_output(src, dest, reference)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--bin", type=Path, default=Path("target/release/examples"))
    parser.add_argument("--cpp", type=Path, default=Path("target/benchdeps/baseline"))
    parser.add_argument("--tmpfs", type=Path, default=Path("/dev/shm"))
    parser.add_argument("--threads", type=int, nargs="+", default=[1, 2, 4])
    parser.add_argument("--rounds", type=int, default=11)
    parser.add_argument("--file-rounds", type=int, default=7)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--suite", choices=["all", "memory", "decode", "locate", "render", "files"],
                        default="all")
    args = parser.parse_args()
    args.bin = args.bin.resolve()
    args.cpp = args.cpp.resolve()
    if (args.rounds < 1 or args.rounds % 2 == 0 or args.repeats < 1
            or args.file_rounds < 1 or args.file_rounds % 2 == 0 or min(args.threads) < 1):
        parser.error("use positive counts and an odd number of rounds")
    edits = list(select(args.source))
    if not edits:
        parser.error("expected the dense record sample")
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        reference, queries = folder / "reference", folder / "queries"
        reference.write_text("".join(f"{r} {a} {b}\n" for r, a, b in edits))
        queries.write_text("".join(f"{r} {'X' * (b-a-2)}\n" for r, a, b in edits))
        print(f"{args.source.stat().st_size} bytes, {len(edits)} edits, "
              f"{sum(b-a for _, a, b in edits)} replacement bytes", flush=True)
        memory(args, edits, queries, reference, folder / "positions")
        if args.suite in ("all", "files"):
            files(args, edits, queries, reference)
    print("completed", flush=True)


if __name__ == "__main__":
    main()
