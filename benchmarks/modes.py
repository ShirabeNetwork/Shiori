"""Matched Linux decode, lookup and save benchmarks. See modes.md for timing details."""
import argparse
import os
from pathlib import Path
import subprocess

from linux import check_positions, pinned_file, rotate
from workload import check_output, select


def measure(command, threads, locked):
    env = dict(os.environ, OMP_NUM_THREADS=str(threads), OMP_DYNAMIC="FALSE")
    env.pop("SHIORI_MLOCK", None)
    if locked:
        env["SHIORI_MLOCK"] = "1"
    # Sample VmHWM inside the executable. wait4 also sees the parent's
    # large locked mapping inherited briefly between fork and exec.
    env["SHIORI_RSS"] = "1"
    output = subprocess.run([str(x) for x in command], env=env, text=True,
                            check=True, stdout=subprocess.PIPE).stdout.strip()
    if locked and not output.startswith("locked_kib="):
        raise RuntimeError("expected locked input")
    if f" t={threads} " not in output:
        raise RuntimeError("unexpected worker count, check -fopenmp")
    return output.replace("\n", " ")


def decode(args, src):
    for rep in range(args.repeats):
        print(f"pass={rep + 1}", flush=True)
        for threads in rotate(args.threads, rep):
            for mode in rotate(["full-vec", "full-spanner", "stream-vec"], rep):
                command = [args.rust.resolve().with_name("throughput"), src, mode,
                           threads, args.rounds]
                result = measure(command, threads, False)
                if "peak_kib=" not in result:
                    raise RuntimeError("no per-process memory sample")
                print(result, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument("--decode", action="store_true", help="compare typed file decoding")
    suite.add_argument("--save", action="store_true", help="include staging, writing and renaming")
    parser.add_argument("--rust", type=Path, default=Path("target/release/examples/locate"))
    parser.add_argument("--cpp", type=Path, default=Path("target/benchdeps/baseline"))
    parser.add_argument("--previous", type=Path, help="optional previous locate binary")
    parser.add_argument("--threads", type=int, nargs="+", default=[1, 4])
    parser.add_argument("--rounds", type=int, default=9)
    parser.add_argument("--repeats", type=int, default=3)
    args = parser.parse_args()
    if args.rounds < 1 or args.rounds % 2 == 0 or args.repeats < 1 or min(args.threads) < 1:
        parser.error("use positive counts and an odd number of rounds")
    if args.decode:
        with pinned_file(args.source, args.source.parent, "disk") as (src, _):
            decode(args, src)
        print("completed", flush=True)
        return
    edits = list(select(args.source))
    if not edits:
        parser.error("expected the dense record sample")
    with pinned_file(args.source, args.source.parent, "disk") as (src, dest):
        requests = src.parent / "requests"
        requests.write_text("".join(f"{r} {'X' * (b-a-2)}\n" for r, a, b in edits))
        reference = src.parent / "reference"
        reference.write_text("".join(f"{r} {a} {b}\n" for r, a, b in edits))
        print(f"{len(edits)} edits, {sum(b-a for _, a, b in edits)} replacement bytes", flush=True)
        for rep in range(args.repeats):
            print(f"pass={rep + 1}", flush=True)
            for threads in rotate(args.threads, rep):
                cases = [(phase, mode) for phase in ["full", "plan", "memory"]
                         for mode in ["batch", "lex", "memmem", "raw"]]
                if args.previous:
                    cases.append(("plan", "previous"))
                cases.append(("reuse", "batch"))
                if threads == 1:
                    cases.extend([("full", "spanner"), ("memory", "spanner")])
                if args.save:
                    cases = [(phase, mode) for phase in ["full-save", "save"]
                             for mode in ["batch", "lex", "memmem"]]
                # Interleave loaders and implementations. No shared editor
                # between warm-up and timed calls except the explicit reuse case.
                for phase, mode in rotate(cases, rep * 5):
                    n = min(args.rounds, 3) if mode == "spanner" else args.rounds
                    if mode == "raw":
                        cmd = [args.cpp.resolve(), src, "raw-" + phase, n]
                    else:
                        old = mode == "previous"
                        binary = args.previous if old else args.rust
                        cmd = [binary.resolve(), src, "batch" if old else mode, threads, n, phase]
                    result = measure([*cmd, requests, dest], threads, phase == "memory")
                    if mode != "previous" and "peak_kib=" not in result:
                        raise RuntimeError("no per-process memory sample")
                    if args.save:
                        check_output(src, dest, reference)
                        dest.unlink()
                    else:
                        check_positions(edits, dest)
                    print("previous-" + result if mode == "previous" else result, flush=True)
    print("completed", flush=True)


if __name__ == "__main__":
    main()
