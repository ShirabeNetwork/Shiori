#!/bin/sh
# Measure resolution separately from APFS/portable file output.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release --example patch
target=${CARGO_TARGET_DIR:-target}
bin="$target/release/examples/patch"
src=fixtures/local/records-100m.toml
temp=$(mktemp -d "$target/batch.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT
python3 benchmarks/workload.py "$src" "$temp/edits"
run() {
    if [ "$(uname -s)" = Darwin ]; then
        /usr/bin/time -l "$bin" "$src" "$@" "$temp/edits" "$temp/out" 2>"$temp/log" || { cat "$temp/log" >&2; exit 1; }
        awk '/maximum resident set size/ { print "peak_rss_bytes=" $1 }' "$temp/log"
    else
        "$bin" "$src" "$@" "$temp/edits" "$temp/out"
    fi
}
echo 'Resolve and plan 62 sparse changes, no output'
run scan-plan 1 7
for n in 1 2 4 6 8 10; do run batch-plan "$n" 11; done
echo 'Resolve, plan and save'
for mode in scan-auto batch; do
    run "$mode" 10 7
    python3 benchmarks/workload.py "$src" "$temp/edits" "$temp/out"
done
