#!/usr/bin/env bash
set -euo pipefail

variant=${1:?variant is required}
rep=${2:?rep is required}
destination=${3:?destination is required}
shift 3
[[ $variant == lib || $variant == rust ]]
[[ $rep =~ ^[123]$ ]]
[[ $# -gt 0 ]]
: "${BENCH_PRODUCT_VERSION:?product version is required}"
: "${BENCH_SOURCE_SHA256:?source hash is required}"
: "${BENCH_PROBE_SHA256:?probe tree hash is required}"
: "${BENCH_PGRX_VERSION:?pgrx version is required}"
: "${BENCH_CPU_METHOD:?CPU method is required}"
: "${BENCH_IMAGE_ID:?image ID is required}"
if [[ " $* " == *" special_mp "* && $# -ne 1 ]]; then
    echo 'special_mp requires an isolated batch' >&2
    exit 2
fi

mkdir -p "$destination"
manifest="$destination/batch-$variant.csv"
if [[ $rep == 1 ]]; then
    printf 'case_name,variant,rep,status\n' > "$manifest"
else
    [[ -f $manifest ]]
fi

for case_name in "$@"; do
    append=0
    if [[ $rep != 1 ]]; then append=1; fi
    if BENCH_REP="$rep" BENCH_APPEND="$append" \
        bash /unit-bench/lib_units/run.sh "$case_name" "$variant" "$destination"; then
        printf '%s,%s,%s,ok\n' "$case_name" "$variant" "$rep" >> "$manifest"
    else
        printf '%s,%s,%s,error\n' "$case_name" "$variant" "$rep" >> "$manifest"
        exit 1
    fi
done
