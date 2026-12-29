"""Define the edit workload independently of any parser benchmark."""
import sys
from itertools import zip_longest
from pathlib import Path


def select(source):
    row = -1
    pos = 0
    prefix = b"name = "
    with source.open("rb") as f:
        for line in f:
            if line.startswith(b"[[record]]"):
                row += 1
            if row >= 0 and (row + 1) % 10000 == 0 and line.startswith(prefix):
                yield row, pos + len(prefix), pos + len(line.rstrip(b"\r\n"))
            pos += len(line)


def check_output(source, output, manifest):
    # Exercise full byte preservation outside the timed processes.
    with source.open("rb") as original, output.open("rb") as edited:
        def unchanged(end):
            while original.tell() < end:
                size = min(1024 * 1024, end - original.tell())
                before = original.read(size)
                if len(before) != size or edited.read(size) != before:
                    raise ValueError(f"unintended edit near {original.tell()-size}")
        for line in manifest.read_text().splitlines():
            row, start, end = map(int, line.split())
            unchanged(start)
            original.seek(end)
            if edited.read(end - start) != b'"' + b'X' * (end - start - 2) + b'"':
                raise ValueError(f"wrong replacement on row {row}")
        unchanged(source.stat().st_size)
        if edited.read(1):
            raise ValueError("unexpected suffix")


def check_dense(source, output):
    record = False
    with source.open("rb") as original, output.open("rb") as edited:
        for before, after in zip_longest(original, edited):
            if before is None or after is None:
                raise ValueError("wrong number of lines")
            if before.startswith(b"[[record]]"):
                record = True
            if record and before.startswith(b"name = "):
                raw = before.rstrip(b"\r\n")
                before = b'name = "' + b'X' * (len(raw) - 9) + b'"' + before[len(raw):]
            if before != after:
                raise ValueError("wrong dense replacement or unintentional change")


if __name__ == "__main__":
    src, plan = map(Path, sys.argv[1:3])
    if sys.argv[2] == "--dense":
        check_dense(src, Path(sys.argv[3]))
    elif len(sys.argv) == 3 or sys.argv[3] == "--requests":
        edits = list(select(src))
        if not edits:
            raise ValueError("expected the dense record sample")
        plan.write_text("".join(f"{r} {a} {b}\n" for r, a, b in edits))
        if len(sys.argv) > 3:
            # Only the ordinal and the unquoted replacement go to the
            # path-based benchmarks. Keep the reference offsets private.
            Path(sys.argv[4]).write_text("".join(
                f"{r} {'X' * (b-a-2)}\n" for r, a, b in edits
            ))
        print(f"{len(edits)} edits, {sum(b-a for _, a, b in edits)} replacement bytes")
    elif sys.argv[3] == "--positions":
        def positions(path):
            return [tuple(map(int, row.split())) for row in path.read_text().splitlines()]
        for expected, actual in zip_longest(positions(plan), positions(Path(sys.argv[4]))):
            if expected != actual:
                raise ValueError(f"expected edit {expected}, got {actual}")
    else:
        check_output(src, Path(sys.argv[3]), plan)
