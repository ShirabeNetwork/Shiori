"""Compare equivalent filter-and-count operations against a whole-file Serde result."""

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path


def checked_run(binary, source, mode, workers, rounds, expected):
    command = [binary, source, mode, str(workers), str(rounds)]
    if sys.platform == "darwin":
        command = ["/usr/bin/time", "-l", *command]
    env = dict(os.environ, SHIORI_RSS="1")
    if mode.startswith("stream-"):
        env.pop("SHIORI_MLOCK", None)
    run = subprocess.run(command, env=env, text=True, capture_output=True, check=False)
    if run.returncode:
        raise RuntimeError(run.stderr or run.stdout)
    line = run.stdout.strip().replace("\n", " ")
    if f" t={workers} " not in line or f" n={expected} " not in line:
        raise ValueError(f"{mode} expected {workers} threads and {expected} matches, got {line}")
    print(line, flush=True)
    if sys.platform == "darwin":
        peak = re.search(r"(\d+)\s+maximum resident set size", run.stderr)
        if not peak:
            raise RuntimeError(run.stderr)
        print(f"peak_rss_bytes={peak[1]}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, default=Path("fixtures/local/records-100m.toml"), nargs="?")
    parser.add_argument("--binary", type=Path, default=Path("target/release/examples/throughput"))
    parser.add_argument("--threads", type=int, nargs="+", default=[1, 4, 10])
    parser.add_argument("--rounds", type=int, default=9)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--methods", nargs="+", default=["vec", "chunks", "ordered", "par", "fold", "spanner"])
    args = parser.parse_args()
    if min(*args.threads, args.rounds, args.repeats) < 1 or args.rounds % 2 == 0:
        parser.error("use positive counts and an odd number of rounds")

    reference = subprocess.check_output([args.binary, args.source, "rows-reference", "1"], text=True)
    expected = int(re.search(r" n=(\d+) ", reference)[1])
    print(reference.strip(), flush=True)
    for i in range(args.repeats):
        print(f"pass={i + 1}", flush=True)
        # Rotate methods and thread counts between independent processes.
        offset = i * len(args.methods) // args.repeats
        start = i % len(args.threads)
        for workers in args.threads[start:] + args.threads[:start]:
            for name in args.methods[offset:] + args.methods[:offset]:
                for prefix in ("rows-", "stream-rows-"):
                    checked_run(args.binary, args.source, prefix + name, workers, args.rounds, expected)


if __name__ == "__main__":
    main()
