#!/usr/bin/env bash
# Build the loader image from vendor/pg_bulkload, add our module from loader/,
# start the T4 container, run the load-worker probe and the stage benches.
# Output lands in tmp/t4-results/{probe,bench}/.
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
# PPBL_GATE_PROJECT and PPBL_GATE_IMAGE (docker/parallel/compose.yaml) keep a second
# checkout's gate off the default project's container, volumes and image tag;
# PPBL_GATE_OVERRIDE adds a compose file (e.g. network_mode: none)
compose=(docker compose -p "${PPBL_GATE_PROJECT:-ppbl-t4}" -f docker/parallel/compose.yaml
    ${PPBL_GATE_OVERRIDE:+-f "$PPBL_GATE_OVERRIDE"})
destination=tmp/t4-results
mkdir -p "$destination/probe" "$destination/bench"
finish() {
    local status=$?
    trap - EXIT
    "${compose[@]}" logs --no-color db > "$destination/probe/db.log" 2>&1 || true
    "${compose[@]}" stop -t 5 db
    exit "$status"
}
trap finish EXIT
# unsafe stays at the .so boundary (loader/src/pg, bl.rs, bulkload.rs, shm.rs,
# lib.rs); the logic modules declare their shared-memory structs Pod and nothing else
if grep -nE 'unsafe' loader/src/{btbuild,direct,dups,exchange,keycmp,link,load,loadstatus,merge,options,probe,runs,sample,sortbuf,spool,toast_writer,worker_pool}.rs \
    | grep -vE 'unsafe impl (crate::shm::|shm::)?Pod for|// SAFETY'; then
    echo "unsafe outside the boundary modules" >&2
    exit 1
fi
# PPBL_GATE_BASE=0: keep the base image ppbl-t1:0 as built (a worktree without
# the vendor/pg_bulkload submodule cannot rebuild it)
if [[ ${PPBL_GATE_BASE:-1} == 1 ]]; then
    docker compose -p ppbl-t4-base -f docker/bench/compose.yaml build db
fi
"${compose[@]}" build db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T db chown postgres:postgres /bench-data
# what earlier loads left in PGDATA/pg_bulkload: a killed load's loadstatus
# (it would count as this run's leftover) and the probe loads' LOGFILEs
"${compose[@]}" exec -T -u postgres db bash -c \
    'd=$(psql -X -Atc "show data_directory")/pg_bulkload; rm -f "$d"/*.loadstatus "$d"/*.log'
# a bench's candidate load (parity/ppbl-loader.sh) may have left pgbulkload.pg_bulkload swapped to ppbl
"${compose[@]}" exec -T -u postgres db psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /parity/ppbl-restore.sql
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/probe.sql > "$destination/probe/probe.log" 2>&1
cat "$destination/probe/probe.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/keycmp.sql > "$destination/probe/keycmp.log" 2>&1
cat "$destination/probe/keycmp.log"
"${compose[@]}" exec -T -u postgres db timeout 300s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/memkey.sql > "$destination/probe/memkey.log" 2>&1
cat "$destination/probe/memkey.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/runs.sql > "$destination/probe/runs.log" 2>&1
cat "$destination/probe/runs.log"
"${compose[@]}" exec -T -u postgres -e INPUT_BYTES=16777216 db bash /bench/prepare.sh
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/sample.sql > "$destination/probe/sample.log" 2>&1
cat "$destination/probe/sample.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/link.sql > "$destination/probe/link.log" 2>&1
cat "$destination/probe/link.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/append.sql > "$destination/probe/append.log" 2>&1
cat "$destination/probe/append.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/unique.sql > "$destination/probe/unique.log" 2>&1
cat "$destination/probe/unique.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/collate.sql > "$destination/probe/collate.log" 2>&1
cat "$destination/probe/collate.log"
probe_started=$(date -u +%Y-%m-%dT%H:%M:%SZ)	# the container's log holds earlier runs too
"${compose[@]}" exec -T -u postgres db timeout 300s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -A -x -f /opt/ppbl/loader/tests/direct.sql > "$destination/probe/direct.log" 2>&1
cat "$destination/probe/direct.log"
bash parallel/check-probe.sh "$destination/probe/direct.log" 511 64
# a fixed-length input's 10-byte tail: pg_bulkload and ppbl each warn of it once
tails=$(grep -c 'WARNING:  Ignore 10 bytes at the end of file' "$destination/probe/direct.log" || true)
[[ $tails == 2 ]] || { echo "probe: tail warnings: $tails (expected pg_bulkload's and ppbl's)"; exit 1; }
# index_stats.sql: its two INDEX_STATS=YES loads each name the table's 40 indexes, whose sort and run
# write times add up to the stage line's before them (each printed to 1 ms); the load without it, no line
stats=$(awk '
    /LOG:  ppbl load: [0-9]+ workers,/ {
        match($0, /sort [0-9.]+ s, run write [0-9.]+ s/)
        split(substr($0, RSTART, RLENGTH), t, " ")
        sort = t[2]; write = t[6]
    }
    /LOG:  ppbl load: index sort\/run write s: / {
        n = split(substr($0, index($0, "write s: ") + 9), parts, ", ")
        s = 0; w = 0
        for (i = 1; i <= n; i++) { k = split(parts[i], f, " "); split(f[k], v, "/"); s += v[1]; w += v[2] }
        tol = 0.0005 * (n + 1)
        printf "%d%s ", n, (s - sort > tol || sort - s > tol || w - write > tol || write - w > tol) ? "!" : ""
    }' "$destination/probe/direct.log")
[[ $stats == "40 40 " ]] || { echo "probe: INDEX_STATS lines: $stats(expected 40 40; ! where the times miss the stage line's)"; exit 1; }
# the run files of sample.sql's pool load ended by an ERROR, logged as removed (log_temp_files = 0)
logged=$(grep -c 'LOG:  temporary file: path "/tmp/ppbl-run-dir-error/' "$destination/probe/sample.log" || true)
[[ $logged -gt 0 ]] || { echo "probe: no removed run file logged"; exit 1; }
# the probe's four WORKER_AFFINITY=YES loads (one fails after the workers are done): 4 workers and
# the leader report their CPU each time, and every load gets the same CPUs (the leader's set is put
# back however a load ends), so each of the 5 CPUs appears four times
"${compose[@]}" logs --no-color --since "$probe_started" db > "$destination/probe/db.log" 2>&1 || true
pinned=$(grep -oE 'ppbl load: pinned to CPU [0-9]+' "$destination/probe/db.log" | sort | uniq -c | awk '$1 != 4 {bad=1} END {print NR (bad ? " uneven" : "")}')
[[ $pinned == 5 ]] || { echo "probe: pinned CPUs: $pinned (expected 5 CPUs, each four times)"; exit 1; }
# Independent, untimed contracts for Rust paths and legacy-compatible behavior.
for fixture in buffered_append duplicate_format filter_subtransaction \
    queue_schema_contract special_mp_contract special_binary_mp_error function_toast_contract; do
    "${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 \
        -v loader=ppbl.load -d postgres \
        -f "/opt/ppbl/loader/tests/${fixture}.sql" > "$destination/probe/${fixture}.log" 2>&1
    cat "$destination/probe/${fixture}.log"
done
"${compose[@]}" exec -T -u postgres db timeout 120s bash \
    /opt/ppbl/loader/tests/stdin_copyin.sh -U postgres -d postgres \
    > "$destination/probe/stdin_copyin.log" 2>&1
cat "$destination/probe/stdin_copyin.log"
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c \
    "COPY (SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 1000) i) TO '/bench-data/temp-toast.csv' WITH (FORMAT csv);"
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /bench-data/temp-toast.csv
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/temp_direct.sql > "$destination/probe/temp_direct.log" 2>&1
cat "$destination/probe/temp_direct.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/fresh_table.sql > "$destination/probe/fresh_table.log" 2>&1
cat "$destination/probe/fresh_table.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/truncate_rollback.sql > "$destination/probe/truncate_rollback.log" 2>&1
cat "$destination/probe/truncate_rollback.log"
"${compose[@]}" exec -T -u postgres db timeout 120s psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/snapshot_visibility.sql > "$destination/probe/snapshot_visibility.log" 2>&1
cat "$destination/probe/snapshot_visibility.log"
if [[ ${RUN_BENCH:-1} == 1 ]]; then
    "${compose[@]}" exec -T -u postgres db timeout 900s psql -X -v ON_ERROR_STOP=1 -d postgres \
        -f /opt/ppbl/loader/bench/whole_load.sql > "$destination/bench/whole_load.log" 2>&1
    cat "$destination/bench/whole_load.log"
fi
