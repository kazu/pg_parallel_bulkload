#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
kind=$1 loader=$2 stage=$3 repeat=$4
suite=${BENCH_SUITE:-profile}
wal=$(runuser -u postgres -- psql -X -Atc 'SHOW wal_level')
destination=/bench-data/results/$suite/$wal-$kind-$loader-$stage-$repeat
if [[ -f $destination/result.csv ]]; then
    exec runuser -u postgres -- env BENCH_SUITE="$suite" \
        bash /bench/case.sh "$@"
fi
mkdir -p "$destination"
chown postgres:postgres "$destination"
case_pid= perf_pid= trace_pid=
stop_children() {
    for pid in "$perf_pid" "$trace_pid" "$case_pid"; do
        if [[ -n $pid ]] && kill -0 "$pid" 2>/dev/null; then
            kill -TERM "$pid"
            wait "$pid" || true
        fi
    done
}
trap stop_children EXIT
(
    set +e
    runuser -u postgres -- env BENCH_SUITE="$suite" MEASURE_PROFILE=1 \
        bash /bench/case.sh "$@"
    printf '%s\n' "$?" > "$destination/case.exit"
) &
case_pid=$!
while [[ ! -f $destination/load.ready ]]; do
    if [[ -f $destination/case.exit ]]; then
        exit "$(cat "$destination/case.exit")"
    fi
    sleep 0.05
done
read -r postmaster < "$PGDATA/postmaster.pid"
perf record -e cpu-clock:u -F 49 -g --call-graph fp -z \
    -p "$postmaster" -o "$destination/perf.data" \
    > "$destination/perf.log" 2>&1 &
perf_pid=$!
strace -f -c -w -e trace=fsync,fdatasync,write,pwrite64,read,pread64 \
    -p "$postmaster" -o "$destination/syscalls.txt" \
    > "$destination/strace.log" 2>&1 &
trace_pid=$!
sleep 0.2
kill -0 "$perf_pid" "$trace_pid"
touch "$destination/load.go"
while [[ ! -f $destination/load.done ]]; do
    sleep 0.05
done
kill -INT "$perf_pid" "$trace_pid"
wait_status=0
wait "$perf_pid" || wait_status=$?
[[ $wait_status == 0 || $wait_status == 130 ]]
perf_pid=
wait_status=0
wait "$trace_pid" || wait_status=$?
[[ $wait_status == 0 || $wait_status == 130 ]]
trace_pid=
perf report --stdio --no-children --call-graph none --percent-limit 0 \
    -i "$destination/perf.data" > "$destination/perf-flat.txt"
perf report --stdio --call-graph graph,0.5 --percent-limit 0.5 \
    -i "$destination/perf.data" > "$destination/perf-stacks.txt"
touch "$destination/profile.done"
wait "$case_pid"
case_pid=
exit "$(cat "$destination/case.exit")"
