#!/bin/sh
# Run after cargo build --release --examples from the workspace root.
set -eu
cd "$(dirname "$0")/.."
bin="${CARGO_TARGET_DIR:-target}/release/examples"
dense=fixtures/local/records-100m.toml
padded=fixtures/local/padded-100m.toml
"$bin/throughput" "$dense" verify 10
# Nearly 100 MiB of comments follow the last row. The original 8 MiB
# batch adapter cannot split that tail. Check the in-memory paths here.
"$bin/throughput" "$padded" verify-contiguous 10
# Separate processes give each configuration a fresh allocator and RSS peak.
measure() {
    if [ "$(uname -s)" = Darwin ]; then
        /usr/bin/time -l "$bin/throughput" "$@" 2>"$time_log" || { cat "$time_log" >&2; exit 1; }
        awk '/maximum resident set size/ { print "peak_rss_bytes=" $1 }' "$time_log"
    else
        "$bin/throughput" "$@"
    fi
}
time_log="$(mktemp)"
trap 'rm -f "$time_log"' EXIT
echo "Dense records, thread count"
for n in 1 2 4 6 8 10; do measure "$dense" chunks "$n" 11; done
echo "Dense records, materialization and reference"
measure "$dense" vec 10 11
measure "$dense" serde 10 7
measure "$dense" whole 1 5
echo "Dense records, alternative target block sizes"
for size in 16 64 128 512 1024 4096; do measure "$dense" chunks 10 11 "$size"; done
echo "Comment-heavy file"
measure "$padded" chunks 10 11
echo "Synthetic layouts"
"$bin/shapes"
