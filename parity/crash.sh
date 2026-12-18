#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
# Another loader runs the same matrix by setting these (see parallel/crash.sh):
# the compose project and file, where the results go, the preparing SQL and
# the pausing FILTER inside the container, and the heap stage's breakpoint.
compose=(docker compose -p "${PARITY_PROJECT:-ppbl-t2}" -f "${PARITY_COMPOSE:-docker/parity/compose.yaml}")
export PARITY_LOADER=${PARITY_LOADER:-/usr/lib/postgresql/18/bin/pg_bulkload}
export PARITY_HEAP_BREAK=${PARITY_HEAP_BREAK:-writer_direct.c:629}
prepare=${PARITY_PREPARE:-/parity/crash-prepare.sql}
pause=${PARITY_PAUSE:-parity.pause_first}
artifact=crash
[[ $PARITY_LOADER == /usr/lib/postgresql/18/bin/pg_bulkload ]] || artifact=crash-candidate
input=/parity-data/crash-input.csv
# ppbl reads the input's seek.zst only
[[ $artifact == crash ]] || input+=.seek.zst
wals=(minimal replica)
sizes=(10000 250000)
warms=(cold warm)
victims=(backend server)
stages=(heap index precommit postcommit)
if [[ -n ${PARITY_CRASH_STAGE:-} ]]; then
    case "$PARITY_CRASH_STAGE" in
        heap|index|precommit|postcommit) stages=("$PARITY_CRASH_STAGE") ;;
        *) echo "invalid crash stage: $PARITY_CRASH_STAGE" >&2; exit 1 ;;
    esac
fi
if [[ ${1:-} == --probe ]]; then
    artifact+=-probe
    wals=(minimal) sizes=(10000) warms=(cold) victims=(server)
fi
destination=${PARITY_RESULTS:-tmp/t2-results}/$artifact
mkdir -p "$destination"
printf 'loader=%s\n' "$PARITY_LOADER" > "$destination/loader.txt"
printf 'wal,rows,warm,stage,victim,reached,check\n' > "$destination/results.csv"
failures=0
for wal in "${wals[@]}"; do
    export WAL_LEVEL=$wal
    "${compose[@]}" up -d --wait --force-recreate db
    for rows in "${sizes[@]}"; do
        for warm in "${warms[@]}"; do
            for stage in "${stages[@]}"; do
                for victim in "${victims[@]}"; do
                    name=$wal-$rows-$warm-$stage-$victim
                    output=/parity-data/$artifact/$name
                    "${compose[@]}" exec -T -u postgres db bash -c 'mkdir -p "$1"; rm -f /parity-data/crash-input.csv "$2" /parity-data/fault.go "$1/reached" "$1/backend.pid"' -- "$output" "$input"
                    "${compose[@]}" exec -T -u postgres db psql -X -v rows="$rows" \
                        -f "$prepare" > "$destination/$name-setup.log" 2>&1
                    if [[ ${PARITY_CHECK_RECOVERY_PAGES:-0} == 1 && ( $stage == heap || $stage == precommit ) ]]; then
                        "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c \
                            "DROP TABLE IF EXISTS parity.recovery_metadata; CREATE TABLE parity.recovery_metadata AS SELECT (pg_relation_size('parity.actual') / current_setting('block_size')::int)::int AS first_block;"
                    fi
                    if [[ $input == *.seek.zst ]]; then
                        "${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 \
                            /parity-data/crash-input.csv > "$destination/$name-convert.log" 2>&1
                    fi
                    if [[ $warm == warm ]]; then
                        "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 \
                            -c 'SET enable_seqscan=off; SELECT id FROM parity.actual ORDER BY id; SELECT label FROM parity.actual ORDER BY label' \
                            > "$destination/$name-warm.log" 2>&1
                    fi
                    "${compose[@]}" exec -T -u postgres db bash -c \
                        'printf "INPUT=%s\nOUTPUT=parity.actual\nTYPE=CSV\nWRITER=DIRECT\nFILTER=%s(bigint,text,integer)\n" "$3" "$2" > "$1/load.ctl"' -- "$output" "$pause" "$input"
                    "${compose[@]}" exec -d -u root -e PARITY_LOADER -e PARITY_HEAP_BREAK \
                        -e PARITY_INDEX_BREAK -e PARITY_INDEX_IGNORE -e PARITY_LOADER_OPTS db \
                        bash /parity/crash-arm.sh "$stage" "$output"
                    reached=0
                    for ((attempt=0; attempt<200; ++attempt)); do
                        if "${compose[@]}" exec -T db test -f "$output/reached"; then reached=1; break; fi
                        sleep 0.1
                    done
                    if [[ $reached == 0 ]]; then
                        printf '%s,%s,%s,%s,%s,0,NOT_RUN\n' "$wal" "$rows" "$warm" "$stage" "$victim" >> "$destination/results.csv"
                        "${compose[@]}" stop -t 3 db
                        failures=$((failures+1))
                    else
                        # PARITY_KILL_AFTER: seconds for the other load workers to write their extents
                        sleep "${PARITY_KILL_AFTER:-0}"
                        if [[ $victim == server ]]; then
                            docker kill --signal=KILL "$("${compose[@]}" ps -q db)" > "$destination/$name-kill.log"
                        else
                            "${compose[@]}" exec -T db bash -c 'kill -KILL "$(cat "$1/backend.pid")"' -- "$output"
                        fi
                    fi
                    container=$("${compose[@]}" ps -aq db)
                    bash parity/restart.sh > "$destination/$name-recovery.log" 2>&1
                    docker logs "$container" > "$destination/$name-server.log" 2>&1
                    if [[ $reached == 1 ]]; then
                        set +e
                        pages=0
                        if [[ ${PARITY_CHECK_RECOVERY_PAGES:-0} == 1 && ( $stage == heap || $stage == precommit ) ]]; then
                            "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 \
                                -f /parity/crash-recovery-pages.sql > "$destination/$name-pages.log" 2>&1
                            pages=$?
                        fi
                        "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 \
                            -v stage="$stage" -f /parity/crash-check.sql > "$destination/$name-check.log" 2>&1
                        check=$?
                        "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 \
                            -v target=parity.actual -f /parity/physical.sql > "$destination/$name-physical.log" 2>&1
                        physical=$?
                        check=$((check+physical+pages))
                        set -e
                        [[ $check == 0 ]] || failures=$((failures+1))
                        printf '%s,%s,%s,%s,%s,1,%s\n' "$wal" "$rows" "$warm" "$stage" "$victim" "$check" >> "$destination/results.csv"
                    fi
                done
            done
        done
    done
done
baseline=tmp/t2-results/crash/results.csv
[[ ${1:-} != --probe ]] || baseline=tmp/t2-results/crash-probe/results.csv
if [[ $artifact == crash-candidate* && -f $baseline ]]; then
    awk -f parity/compare-crash.awk "$baseline" "$destination/results.csv" > "$destination/comparison.csv"
fi
printf 'failed_crashes=%s\n' "$failures"
[[ $failures == 0 ]]
