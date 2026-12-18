#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
compose=(docker compose -p "${PARITY_PROJECT:-ppbl-t2-scale}" -f "${PARITY_COMPOSE:-docker/bench/compose.yaml}" -f docker/parity/scale-compose.yaml)
export PROFILE=0 WAL_LEVEL=minimal
export PARITY_LOADER=${PARITY_LOADER:-/usr/lib/postgresql/18/bin/pg_bulkload}
prepare_loader=${PARITY_PREPARE_LOADER:-}
export BENCH_SUITE=${BENCH_SUITE:-scale-$(date -u +%Y%m%dT%H%M%SZ)}
destination=${PARITY_RESULTS:-tmp/t2-results}/bench/$BENCH_SUITE
mkdir -p "$destination"
if [[ ${1:-} != --worker ]]; then
    started=$SECONDS
    finish() {
        local status=$?
        trap - EXIT
        "${compose[@]}" logs --no-color db >> "$destination/db.log" 2>&1 || true
        "${compose[@]}" stop -t 3 db
        container=$("${compose[@]}" ps -aq db)
        docker cp "$container:/bench-data/results/$BENCH_SUITE/." "$destination/"
        printf 'exit=%s\nelapsed_seconds=%s\n' "$status" "$((SECONDS-started))" > "$destination/run.status"
        [[ $status == 0 && $((SECONDS-started)) -lt 600 ]]
    }
    trap finish EXIT
    timeout --signal=TERM --kill-after=5s 570s /usr/bin/time -v bash "$0" --worker \
        > "$destination/run.log" 2> "$destination/run.err"
    exit
fi
"${compose[@]}" build db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres -e INPUT_BYTES="${INPUT_BYTES:-268435456}" db bash /bench/prepare.sh
"${compose[@]}" exec -T -u postgres -e BENCH_SUITE db bash -c \
    'mkdir -p /bench-data/results/"$BENCH_SUITE"; { uname -a; postgres --version; pg_bulkload --version; cat /sys/fs/cgroup/memory.max; sha256sum /bench/*.sh /bench/*.sql /bench/generate.c /parity/loader.sh; } > /bench-data/results/"$BENCH_SUITE"/manifest.txt'
for cores in 1 2 4 8 16; do
    export BENCH_CPUS=$cores
    "${compose[@]}" logs --no-color db >> "$destination/db.log" 2>&1 || true	# the recreate drops the log
    "${compose[@]}" up -d --wait --force-recreate db
    "${compose[@]}" exec -T -u postgres -e BENCH_SUITE db bash -c \
        'mkdir -p /bench-data/results/"$BENCH_SUITE"; cat /sys/fs/cgroup/cpu.max > /bench-data/results/"$BENCH_SUITE"/cpu-"$1".txt' -- "$cores"
    for repeat in 1 2 3; do
        roles=(baseline candidate)
        [[ $repeat != 2 ]] || roles=(candidate baseline)
        for kind in ${BENCH_KINDS:-narrow toast indexes}; do
            for role in "${roles[@]}"; do
                # each side's input: the plain file (.data) or the seek.zst, which
                # pg_bulkload reads through zstd -dc and a FIFO (bench/case.sh)
                executable=pg_bulkload
                input_suffix=${BENCH_BASELINE_INPUT:-.data}
                if [[ $role != baseline ]]; then
                    executable=/parity/loader.sh
                    input_suffix=${BENCH_CANDIDATE_INPUT:-.seek.zst}
                fi
                if [[ -n $prepare_loader ]]; then
                    "${compose[@]}" exec -T -u postgres db "$prepare_loader" "$role"
                fi
                "${compose[@]}" exec -T -u postgres -e PARITY_LOADER \
                    -e PPBL_LIBRARY_PREPARED="${prepare_loader:+1}" \
                    -e PARITY_WORKERS_FLAG -e PARITY_WORKERS="$cores" -e PARITY_LOADER_OPTS \
                    -e BENCH_LOADER="$executable" -e BENCH_SUITE="$BENCH_SUITE/$cores-$role" \
                    -e BENCH_INPUT_SUFFIX="$input_suffix" \
                    db timeout --kill-after=2s 20s bash /bench/case.sh "$kind" "${BENCH_WRITER:-direct}" 0 "$repeat"
            done
        done
    done
done
"${compose[@]}" exec -T -u postgres -e BENCH_SUITE -e PARITY_LOADER -e PARITY_WORKERS_FLAG \
    db bash /parity/summarize-scale.sh
