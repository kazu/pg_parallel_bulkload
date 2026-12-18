#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
compose=(docker compose -f docker/parallel/sort-bench-compose.yaml)
out=tmp/sort-compare
mkdir -p "$out"
"${compose[@]}" build db > "$out/build.log" 2>&1
"${compose[@]}" up -d --wait --no-build db > "$out/start.log" 2>&1
finish() {
    "${compose[@]}" exec -T db cat /proc/stat > "$out/load-stat-after"
    "${compose[@]}" logs --no-color db > "$out/db.log" 2>&1
    "${compose[@]}" stop -t 5 db > "$out/stop.log" 2>&1
}
trap finish EXIT
"${compose[@]}" exec -T -u postgres db psql -X -q -v ON_ERROR_STOP=1 -d postgres \
    -c 'DROP SCHEMA IF EXISTS sort_compare CASCADE' > "$out/reset.log" 2>&1
"${compose[@]}" exec -T db bash -c \
    'uname -a; cat /sys/fs/cgroup/cpu.max /sys/fs/cgroup/memory.max; postgres --version; sha256sum /usr/lib/postgresql/18/lib/ppbl_sort_compare.so' \
    > "$out/environment.txt"
"${compose[@]}" exec -T db cat /proc/stat > "$out/load-stat-before"
"${compose[@]}" exec -T -u postgres db bash -c \
    'ulimit -v 4194304; /usr/bin/time -v psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /bench/sort-compare.sql' \
    > "$out/results.csv" 2> "$out/run.log"
