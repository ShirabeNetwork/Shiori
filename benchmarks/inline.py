"""Generate two nested inline-table workloads, verify all fields and time each in a fresh process."""

import argparse
import re
import subprocess
import tempfile
from pathlib import Path

from rows import checked_run


def generate(path, target, escaped):
    with path.open("wb") as file:
        file.write(b"[Rule]\nrules = [\n")
        i = 0
        while file.tell() < target - 2:
            pattern = (rb'rule-\"\\\u96EA}, {#]\t' if escaped else b"rule-")
            action = "allow" if i % 3 else "deny"
            active = "true" if i % 5 else "false"
            row = (b'  { id = %d, pattern = "%s%d.example.org", action = "%s", '
                   b'ports = [80, 443], active = %s },\n') % (
                       i, pattern, i, action.encode(), active.encode())
            if file.tell() + len(row) + 2 > target:
                file.write(b" " * (target - file.tell() - 2))
                break
            file.write(row)
            i += 1
        file.write(b"]\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/examples/inline"))
    parser.add_argument("--threads", type=int, nargs="+", default=[1, 4, 10])
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--repeats", type=int, default=3)
    args = parser.parse_args()
    if min(*args.threads, args.rounds, args.mib, args.repeats) < 1 or args.rounds % 2 == 0:
        parser.error("use positive counts and an odd number of rounds")
    Path("target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir="target") as folder:
        for shape in ("plain", "escaped"):
            path = Path(folder) / f"{shape}.toml"
            generate(path, args.mib << 20, shape == "escaped")
            result = subprocess.check_output(
                [args.binary, path, "verify", str(max(args.threads)), "1"], text=True)
            print(f"shape={shape} {result.strip()}", flush=True)
            rows, hits = map(int, re.search(r"rows=(\d+) hits=(\d+)", result).groups())
            for method in ["spanner", "serde"]:
                checked_run(args.binary, path, method, 1, 3, rows)
            jobs = [(method, t) for t in args.threads for method in ("vec", "split", "count", "stream-count")]
            for index in range(args.repeats):
                print(f"pass={index + 1}", flush=True)
                offset = index * len(jobs) // args.repeats
                for method, t in jobs[offset:] + jobs[:offset]:
                    expected = hits if method.endswith("count") else rows
                    checked_run(args.binary, path, method, t, args.rounds, expected)


if __name__ == "__main__":
    main()
