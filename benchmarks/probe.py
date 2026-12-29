"""Show the semantic cost of literal-marker search, outside all timers."""
from pathlib import Path
from subprocess import run, DEVNULL
import sys
import tempfile


def probe(rust, cpp, folder, memory=False):
    # All real names have the same encoded length. A wrong ordinal can
    # pass a length check, so compare the actual source spans.
    prefix = b'message = """\n[[record]]\nname = "bad"\n"""\n'
    record = b'[[record]]\nname = "old"\n'
    source = folder / "multiline.toml"
    source.write_bytes(prefix + record * 60_000)
    queries = folder / "requests"
    rows = [9999, 49_999]
    queries.write_text("".join(f"{n} XXX\n" for n in rows))

    def spans(delta):
        for row in rows:
            start = len(prefix) + (row + delta) * len(record) + record.index(b'"')
            yield row, start, start + 5

    print("Multiline string with a header-shaped line, untimed position check")
    modes = ["batch", "lex", "memmem", "raw"] if memory else [
        "batch", "lex", "spanner", "toml-edit", "toml++", "memmem", "raw"
    ]
    for mode in modes:
        dest = folder / mode
        if mode in ("toml++", "raw"):
            command = [cpp, source, mode + ("-memory" if memory else "-plan"), "1"]
        else:
            command = [rust, source, mode, "4" if memory else "10", "1", "memory" if memory else "plan"]
        run([*command, queries, dest], check=True, stdout=DEVNULL)
        actual = [tuple(map(int, line.split())) for line in dest.read_text().splitlines()]
        if actual == list(spans(0)):
            print(f"{mode} matches both target records")
        elif mode in ("memmem", "raw") and actual == list(spans(-1)):
            print(f"{mode} selects the preceding records (literal marker counted as a header)")
        else:
            raise ValueError(f"{mode} unexpected spans {actual}")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        probe(sys.argv[1], sys.argv[2], Path(temp), "--memory" in sys.argv[3:])
