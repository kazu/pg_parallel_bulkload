#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
export SORT_BENCH_CPUS=8
compose=(docker compose -f docker/parallel/sort-bench-compose.yaml)
out=tmp/sort-compare-8
mkdir -p "$out"
"${compose[@]}" up -d --wait --no-build db > "$out/start.log" 2>&1
finish() {
    "${compose[@]}" exec -T db cat /proc/stat > "$out/load-stat-after"
    "${compose[@]}" exec -T db cat /sys/fs/cgroup/cpu.stat > "$out/cpu-after"
    "${compose[@]}" logs --no-color db > "$out/db.log" 2>&1
    "${compose[@]}" stop -t 5 db > "$out/stop.log" 2>&1
}
trap finish EXIT
# The serial run prepared the four indexes and SQL entry point. Only the
# measured SELECT is repeated by eight backend processes; no concurrent DDL.
"${compose[@]}" exec -T db bash -c \
    'cat /sys/fs/cgroup/cpu.max /sys/fs/cgroup/memory.max; sha256sum /usr/lib/postgresql/18/lib/ppbl_sort_compare.so' \
    > "$out/environment.txt"
"${compose[@]}" exec -T db cat /proc/stat > "$out/load-stat-before"
"${compose[@]}" exec -T db cat /sys/fs/cgroup/cpu.stat > "$out/cpu-before"
started=$EPOCHREALTIME
pids=()
for worker in 1 2 3 4 5 6 7 8; do
    "${compose[@]}" exec -T -u postgres db bash -c \
        'ulimit -v 4194304; tail -n 1 /bench/sort-compare.sql | psql -X -q -v ON_ERROR_STOP=1 -d postgres' \
        > "$out/worker-$worker.csv" 2> "$out/worker-$worker.log" &
    pids+=("$!")
done
status=0
for pid in "${pids[@]}"; do
    wait "$pid" || status=1
done
printf '%s %s\n' "$started" "$EPOCHREALTIME" > "$out/interval.txt"
exit "$status"
