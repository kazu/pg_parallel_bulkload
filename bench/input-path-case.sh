#!/usr/bin/env bash
# The input-only SQL probe; use the same cache/resource observations as case.sh.
set -euo pipefail
ulimit -v 4194304
workers=$1 affinity=$2 verify=$3 destination=$4
[[ $workers =~ ^(1|2|4|8|16)$ ]]
[[ $affinity == true || $affinity == false ]]
[[ $verify == true || $verify == false ]]
mkdir -p "$destination"
trap 'status=$?; printf "%s\n" "$status" > "$destination/exit"' EXIT
psql=(psql -X -q -v ON_ERROR_STOP=1 -d postgres)
"${psql[@]}" -f /bench/input-path.sql
"${psql[@]}" -c CHECKPOINT
input=/bench-data/csv-input.seek.zst
/bench-data/generate evict "$input"
fincore "$input" > "$destination/input-cache.txt"
cat /sys/fs/cgroup/io.stat > "$destination/load-io-before"
cat /sys/fs/cgroup/cpu.stat > "$destination/load-cpu-before"
cat /proc/stat > "$destination/load-stat-before"
started=$EPOCHREALTIME
"${psql[@]}" --csv -c "SELECT * FROM public.bench_input_path('$input',$workers,$affinity,$verify)" > "$destination/stages.csv"
finished=$EPOCHREALTIME
cat /sys/fs/cgroup/io.stat > "$destination/load-io-after"
cat /sys/fs/cgroup/cpu.stat > "$destination/load-cpu-after"
cat /proc/stat > "$destination/load-stat-after"
awk -v a="$started" -v b="$finished" 'BEGIN { printf "%.6f\n", b-a }' > "$destination/command.seconds"
