#!/usr/bin/env bash
# The existing task008 CSV fixture preparation, shared by whole and input-only cases.
set -euo pipefail
ulimit -v 4194304
: "${INPUT_BYTES:=268435456}"
cc -std=c11 -O2 -Wall -Wextra -Werror /bench/generate.c -o /bench-data/generate
path=/bench-data/csv-input
fingerprint="$(sha256sum /bench/generate.c):$INPUT_BYTES:1:csv:seek.zst"
if [[ -s $path.data && -s $path.seek.zst && -f $path.ready && $(cat "$path.ready") == "$fingerprint" ]]; then
    printf '%s\n' "$INPUT_BYTES" > /bench-data/input.bytes
    exit 0
fi
rm -f "$path.ready"
/usr/bin/time -v /bench-data/generate csv "$INPUT_BYTES" 1 > "$path.data" 2> "$path.meta"
seekzstdsep convert --frame-size 1048576 "$path.data" "$path.seek.zst"
printf '%s\n' "$fingerprint" > "$path.ready"
printf '%s\n' "$INPUT_BYTES" > /bench-data/input.bytes
