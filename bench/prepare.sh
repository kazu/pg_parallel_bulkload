#!/usr/bin/env bash
# Untimed functional-gate setup. Benchmarks use prepare.nu for GNU time metadata.
set -euo pipefail
ulimit -v 4194304
bytes=${INPUT_BYTES:-268435456}
cc -std=c11 -O2 -Wall -Wextra -Werror /bench/generate.c -o /bench-data/generate
generator_hash=$(sha256sum /bench/generate.c)
# sample: the four columns loader/tests/sample.sql and direct.sql load
for kind in csv toast duplicate fixed tbl sample; do
    path=/bench-data/$kind-input
    fingerprint="$generator_hash:$bytes:1:$kind:seek.zst"
    # the seek.zst twin; a .tbl.seek.zst name tells ppbl the records are dbgen's
    twin=$path.seek.zst
    [[ $kind != tbl ]] || twin=$path.tbl.seek.zst
    if [[ -s $path.data && -s $twin && -f $path.ready && $(cat "$path.ready") == "$fingerprint" ]]; then
        continue
    fi
    rm -f "$path.ready"
    /bench-data/generate "$kind" "$bytes" 1 \
        > "$path.data" 2> "$path.meta"
    # the same bytes as seek.zst for ppbl: 1 MiB frames cut at records (the
    # fixed kind's records are 921 bytes, tbl's end with "|\n"; bench/generate.c)
    if [[ $kind == fixed ]]; then
        seekzstdsep convert --frame-size 1048576 --finder fixed --finder-arg 921 "$path.data" "$twin"
    elif [[ $kind == tbl ]]; then
        seekzstdsep convert --frame-size 1048576 --separator $'|\n' "$path.data" "$twin"
    else
        seekzstdsep convert --frame-size 1048576 "$path.data" "$twin"
    fi
    printf '%s\n' "$fingerprint" > "$path.ready"
done
printf '%s\n' "$bytes" > /bench-data/input.bytes
