#!/usr/bin/env bash
# T5's single-file and append measurements (notes/T5.md 10) in the T4 container,
# ppbl as the candidate through parity/ppbl-loader.sh as parallel/scale.sh does:
# one CPU budget, the indexes table, three repeats, the baseline (pg_bulkload)
# once per repeat and the candidate once per MERGE_WORKERS value given.
#   parallel/merge-scale.sh <cpus> <workers> <stage> <merge-workers>...
# <workers> is the candidate's PARALLEL_WORKERS, <stage> the seeded loads of
# the input before the measured one (0, 1, 4: the append cases).
# BENCH_INPUT_BYTES sizes the input (16 MiB); BENCH_LOADER_OPTS adds options
# to every candidate load (e.g. SORT_BUFFER_BYTES=33554432); BENCH_TIMEOUT
# is one load's limit in seconds (600); BENCH_BASELINE=0 skips pg_bulkload
# (one process: its time does not depend on the CPUs); BENCH_TRUNCATE=1 loads
# both with TRUNCATE=YES.  Results land in
# tmp/t4-results/bench/<suite>/ with the container's log, where every load
# left its per-stage line ("ppbl load: ..."); parallel/summ-merge.nu tabulates them.
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
cpus=$1 workers=$2 stage=$3
shift 3
compose=(docker compose -p ppbl-t4 -f docker/parallel/compose.yaml)
export PROFILE=0 WAL_LEVEL=minimal BENCH_CPUS=$cpus
export PARITY_LOADER=/parity/ppbl-loader.sh
export BENCH_SUITE=${BENCH_SUITE:-t5-merge-$(date -u +%Y%m%dT%H%M%SZ)}
destination=tmp/t4-results/bench/$BENCH_SUITE
mkdir -p "$destination"
finish() {
    local status=$?
    trap - EXIT
    "${compose[@]}" logs --no-color db >> "$destination/db.log" 2>&1 || true
    "${compose[@]}" stop -t 3 db
    container=$("${compose[@]}" ps -aq db)
    docker cp "$container:/bench-data/results/$BENCH_SUITE/." "$destination/"
    exit "$status"
}
trap finish EXIT
"${compose[@]}" up -d --wait --force-recreate db
"${compose[@]}" exec -T db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres -e INPUT_BYTES="${BENCH_INPUT_BYTES:-16777216}" db bash /bench/prepare.sh
"${compose[@]}" exec -T -u postgres -e BENCH_SUITE db bash -c \
    'mkdir -p /bench-data/results/"$BENCH_SUITE"; cat /sys/fs/cgroup/cpu.max > /bench-data/results/"$BENCH_SUITE"/cpu.txt'
printf 'cpus=%s workers=%s stage=%s merge_workers=%s input_bytes=%s kind=%s baseline_input=%s candidate_input=%s truncate=%s\n' \
    "$cpus" "$workers" "$stage" "$*" "${BENCH_INPUT_BYTES:-16777216}" "${BENCH_KIND:-indexes}" \
    "${BENCH_BASELINE_INPUT:-.data}" "${BENCH_CANDIDATE_INPUT:-.seek.zst}" "${BENCH_TRUNCATE:-0}" \
    > "$destination/settings.txt"
# role, loader options, the case's directory under the suite
load() {
    # each side's input: the plain file (.data) or the seek.zst, which pg_bulkload
    # reads through zstd -dc and a FIFO (bench/case.sh)
    local executable=pg_bulkload input_suffix=${BENCH_BASELINE_INPUT:-.data}
    if [[ $1 != baseline ]]; then
        executable=/parity/loader.sh
        input_suffix=${BENCH_CANDIDATE_INPUT:-.seek.zst}
    fi
    "${compose[@]}" exec -T -u postgres db /parity/ppbl-prepare.sh "$1"
    "${compose[@]}" exec -T -u postgres -e PARITY_LOADER -e PPBL_LIBRARY_PREPARED=1 \
        -e PARITY_WORKERS="$workers" -e PARITY_LOADER_OPTS="$2 ${BENCH_LOADER_OPTS:-}" \
        -e BENCH_LOADER="$executable" -e BENCH_SUITE="$BENCH_SUITE/$3" \
        -e BENCH_INPUT_SUFFIX="$input_suffix" -e BENCH_TRUNCATE="${BENCH_TRUNCATE:-0}" \
        db timeout --kill-after=2s "${BENCH_TIMEOUT:-600}s" bash /bench/case.sh "${BENCH_KIND:-indexes}" direct "$stage" "$repeat"
}
for repeat in 1 2 3; do
    [[ ${BENCH_BASELINE:-1} == 0 ]] || load baseline "" baseline
    for m in "$@"; do
        load candidate "MERGE_WORKERS=$m" "candidate-m$m"
    done
done
