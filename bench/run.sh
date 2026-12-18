#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
compose=(docker compose -p ppbl-t1-compact -f docker/bench/compose.yaml)
export PROFILE=0 WAL_LEVEL=minimal
export BENCH_SUITE=${BENCH_SUITE:-compact-$(date -u +%Y%m%dT%H%M%SZ)}
destination=tmp/t1-results/$BENCH_SUITE
mkdir -p "$destination"
if [[ ${1:-} != --worker ]]; then
    started=$SECONDS
    worker_pid=
    cancel() {
        trap - INT TERM
        [[ -z $worker_pid ]] || kill -TERM "$worker_pid" 2>/dev/null || true
        timeout --kill-after=1s 9s "${compose[@]}" stop -t 3 db || true
        printf 'interrupted=1\nelapsed_seconds=%s\n' "$((SECONDS-started))" > "$destination/run.status"
        exit 130
    }
    trap cancel INT TERM
    # Reserve time for stopping the container and preserving results.
    set +e
    timeout --signal=TERM --kill-after=5s 570s bash "$0" --worker &
    worker_pid=$!
    wait "$worker_pid"
    status=$?
    timeout --kill-after=1s 9s "${compose[@]}" stop -t 3 db
    stop_status=$?
    trap - INT TERM
    container=$(timeout 2s "${compose[@]}" ps -a -q db)
    [[ -z $container ]] || timeout --kill-after=1s 8s docker cp \
        "$container:/bench-data/results/$BENCH_SUITE/." "$destination/"
    elapsed=$((SECONDS-started))
    printf 'elapsed_seconds=%s\nworker_status=%s\nstop_status=%s\n' \
        "$elapsed" "$status" "$stop_status" | tee "$destination/run.status"
    [[ $status == 0 && $stop_status == 0 && $elapsed -lt 600 ]]
    exit
fi
"${compose[@]}" build db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres -e INPUT_BYTES="${INPUT_BYTES:-268435456}" db bash /bench/prepare.sh
"${compose[@]}" exec -T -u postgres db bash -c \
    'mkdir -p /bench-data/results/"$1"; sha256sum /bench/*.sh /bench/*.sql /bench/generate.c > /bench-data/results/"$1"/manifest.sha256' -- "$BENCH_SUITE"
failures=0
run_case() {
    printf 'case wal=%s kind=%s loader=%s stage=%s repeat=%s\n' "$WAL_LEVEL" "$@"
    if ! "${compose[@]}" exec -T -u postgres -e BENCH_SUITE="$BENCH_SUITE" \
        db timeout --kill-after=2s 20s bash /bench/case.sh "$@"; then
        failures=$((failures+1))
        # Record the failed load without investigating or retrying it.
        "${compose[@]}" exec -T -u postgres db pg_isready -q
    fi
}
for repeat in 1 2 3; do
    loaders=(direct copy_indexed)
    [[ $repeat != 2 ]] || loaders=(copy_indexed direct)
    for kind in narrow toast indexes duplicate_old duplicate_new check filter special collation fixed; do
        for loader in "${loaders[@]}"; do run_case "$kind" "$loader" 0 "$repeat"; done
    done
    for loader in parallel buffered copy_build; do run_case narrow "$loader" 0 "$repeat"; done
    for stage in 1 2; do
        for loader in direct parallel buffered copy_indexed copy_build; do
            run_case narrow "$loader" "$stage" "$repeat"
        done
    done
done
export WAL_LEVEL=replica
"${compose[@]}" up -d --wait --force-recreate db
for repeat in 1 2 3; do
    for loader in direct parallel buffered copy_indexed copy_build; do
        run_case narrow "$loader" 0 "$repeat"
    done
done
"${compose[@]}" exec -T -u postgres db bash /bench/summarize.sh "$BENCH_SUITE"
export PROFILE=1 WAL_LEVEL=minimal
"${compose[@]}" build db
"${compose[@]}" up -d --wait --force-recreate db
"${compose[@]}" exec -T -u postgres -e INPUT_BYTES=8388608 db bash /bench/prepare.sh
for kind in narrow toast indexes; do
    printf 'profile kind=%s loader=direct input_bytes=8388608\n' "$kind"
    if ! "${compose[@]}" exec -T -e BENCH_SUITE="$BENCH_SUITE/profiles" \
        db timeout --kill-after=2s 25s bash /bench/profile.sh "$kind" direct 0 1; then
        printf 'profile unavailable: %s (see saved logs)\n' "$kind"
    fi
done
printf 'failed_cases=%s\n' "$failures"
[[ $failures == 0 ]]
