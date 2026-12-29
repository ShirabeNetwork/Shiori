#!/bin/sh
# Usage: ./benchmarks/compare.sh [all|strong|parse|edit|clone|dense|index]
set -eu
cd "$(dirname "$0")/.."
part=${1:-all}
case "$part" in all|strong|parse|edit|clone|dense|index) ;; *) echo 'expected all, strong, parse, edit, clone, dense or index' >&2; exit 2 ;; esac
target=${CARGO_TARGET_DIR:-target}
bin="$target/release/examples"
deps="$target/benchdeps"
dense=fixtures/local/records-100m.toml
if [ ! -f "$dense" ]; then echo "Run ./fixtures/generate.sh first" >&2; exit 1; fi
mkdir -p "$deps"
if [ ! -f "$deps/toml.hpp" ]; then
    curl -fsSL https://raw.githubusercontent.com/marzer/tomlplusplus/v3.5.2/toml.hpp -o "$deps/toml.hpp.tmp"
    mv "$deps/toml.hpp.tmp" "$deps/toml.hpp"
fi
cargo build --locked --release --example throughput --example patch --example locate
"${CXX:-c++}" -std=c++20 -O3 -march=native -DNDEBUG -I "$deps" benchmarks/baseline.cpp -o "$deps/baseline"
temp=$(mktemp -d "$deps/run.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT
time_log="$temp/time"
measure() {
    if [ "$(uname -s)" = Darwin ]; then
        /usr/bin/time -l "$@" 2>"$time_log" || { cat "$time_log" >&2; exit 1; }
        awk '/maximum resident set size/ { print "peak_rss_bytes=" $1 }' "$time_log"
    else
        "$@"
    fi
}

if [ "$part" = strong ] || [ "$part" = all ]; then
    echo "100 MiB, continuous typed Vec from memory, 256 KiB blocks"
    "$bin/throughput" "$dense" verify 10
    for n in 1 4 10; do
        measure "$bin/throughput" "$dense" vec "$n" 11
        measure "$bin/throughput" "$dense" spanner-split "$n" 11
    done
    for mode in spanner-split vec vec spanner-split; do
        measure "$bin/throughput" "$dense" "$mode" 10 11
    done
    measure "$bin/throughput" "$dense" spanner 1 7
    echo "100 MiB, independent row and value queries"
    python3 benchmarks/workload.py "$dense" "$temp/reference" --requests "$temp/queries"
    queries() {
        result="$temp/$1-$2-$phase"
        case "$1" in
            raw|toml++) measure "$deps/baseline" "$dense" "$1-$phase" "$3" "$temp/queries" "$result" ;;
            *) measure "$bin/locate" "$dense" "$1" "$2" "$3" "$phase" "$temp/queries" "$result" ;;
        esac
        if [ "$phase" = plan ]; then
            python3 benchmarks/workload.py "$dense" "$temp/reference" --positions "$result"
        else
            python3 benchmarks/workload.py "$dense" "$temp/reference" "$result"
        fi
        rm "$result"
    }
    for phase in plan save; do
        if [ "$phase" = save ] && ! { [ "$(uname -s)" = Darwin ] && cp -c "$dense" "$temp/cow-test" 2>/dev/null; }; then
            echo "Skipping matched saves, requires APFS cloning on macOS"
            break
        fi
        echo "$phase, file open and lookup included"
        for mode in batch lex memmem; do queries "$mode" 1 11; done
        # Vary order across three fresh processes per parallel implementation.
        for order in 'batch lex memmem raw' 'raw memmem lex batch' 'lex raw batch memmem'; do
            for mode in $order; do queries "$mode" 10 11; done
        done
        queries spanner 10 7
        queries toml++ auto 7
        queries toml-edit 10 5
        echo "$phase results match the reference"
    done
    python3 benchmarks/probe.py "$bin/locate" "$deps/baseline"
    if [ "$part" = strong ]; then exit 0; fi
fi

if [ "$part" = all ] || [ "$part" = parse ]; then
    echo "100 MiB, parse from memory"
    "$bin/throughput" "$dense" verify 10
    for n in 1 2 4 6 8 10; do measure "$bin/throughput" "$dense" chunks "$n" 11; done
    measure "$bin/throughput" "$dense" vec 1 11
    measure "$bin/throughput" "$dense" vec 10 11
    measure "$bin/throughput" "$dense" serde 10 7
    measure "$bin/throughput" "$dense" whole 1 5
    measure "$bin/throughput" "$dense" spanner 1 5
    for n in 1 10; do measure "$bin/throughput" "$dense" table "$n" 7; done
    measure "$bin/throughput" "$dense" spanner-dom 1 5
    measure "$deps/baseline" "$dense" toml++ 5
fi
if [ "$part" != parse ] && [ "$part" != dense ]; then
    echo "100 MiB, file editing"
    manifest="$temp/edits"
    out="$temp/out"
    python3 benchmarks/workload.py "$dense" "$manifest"
    edit() {
        measure "$@" "$manifest" "$out"
        python3 benchmarks/workload.py "$dense" "$manifest" "$out"
    }
    if [ "$part" != clone ]; then
        echo "Build index once, measure lookups, then save with a warm index"
        for repeat in 1 2 3 4 5; do
            for mode in names lines; do edit "$bin/patch" "$dense" "$mode" 4 11; done
        done
        if [ "$part" = index ]; then exit 0; fi
    fi
    echo "Known offsets, clone if supported"
    for n in 1 2 4 6 8 10; do edit "$bin/patch" "$dense" auto "$n" 11; done
    if [ "$(uname -s)" = Darwin ] && cp -c "$dense" "$temp/probe" 2>/dev/null; then
        edit "$deps/baseline" "$dense" clone 11
        edit "$deps/baseline" "$dense" clone-gcd 11
    fi
    if [ "$part" = clone ]; then exit 0; fi
    echo "Known offsets, materialize whole file"
    for n in 1 2 4 6 8 10; do edit "$bin/patch" "$dense" full "$n" 5; done
    edit "$deps/baseline" "$dense" mmap 5
    echo "Find record names and materialize whole file"
    edit "$bin/patch" "$dense" scan 4 5
    edit "$bin/patch" "$dense" spanner-edit 1 5
    edit "$bin/patch" "$dense" toml-edit 1 3
    echo "Find record names and use automatic clone"
    edit "$bin/patch" "$dense" scan-auto 4 7
fi

if [ "$part" = dense ] || [ "$part" = edit ] || [ "$part" = all ]; then
    echo "Change every name, sequential streaming"
    measure "$bin/patch" "$dense" dense 1 5 - "$temp/out"
    python3 benchmarks/workload.py "$dense" --dense "$temp/out"
fi
