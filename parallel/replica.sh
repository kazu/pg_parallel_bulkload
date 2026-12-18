#!/usr/bin/env bash
# Check the physical standby before a primary read can emit hint-bit WAL.
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
project="ppbl-replica-$$"
export PPBL_GATE_IMAGE=${PPBL_REPLICA_IMAGE:-ppbl-replica:0}
compose=(docker compose -p "$project" -f docker/parallel/compose.yaml -f docker/parallel/replica-compose.yaml)
cleanup() {
    local status=$?
    trap - EXIT
    "${compose[@]}" down -v || status=1
    exit "$status"
}
trap cleanup EXIT
wait_replay() {
    local lsn=$1 replayed=f attempt
    for ((attempt=0; attempt<300; ++attempt)); do
        replayed=$("${compose[@]}" exec -T -u postgres standby psql -X -At -v ON_ERROR_STOP=1 -d postgres -c "SELECT pg_last_wal_replay_lsn() >= '$lsn'::pg_lsn;")
        [[ $replayed == t ]] && return 0
        sleep 0.1
    done
    printf 'standby did not replay through %s\n' "$lsn" >&2
    return 1
}

target=replica_test.data
if [[ ${PPBL_REPLICA_FRESH:-0} == 1 ]]; then
    target=replica_test.fresh
fi
options="'INPUT=/parity-data/replica.csv.seek.zst', 'OUTPUT=$target', 'TYPE=CSV', 'PARALLEL_WORKERS=2'"
expected='1001|1001|1001|500499'
if [[ ${PPBL_REPLICA_LOADER_TRUNCATE:-0} == 1 ]]; then
    options+=", 'TRUNCATE=YES'"
    expected='1000|1000|1000|500500'
fi
for option in "$@"; do
    if [[ ! $option =~ ^[A-Z][A-Z_0-9]*=[A-Za-z0-9]+$ ]]; then
        printf 'invalid option: %s\n' "$option" >&2
        exit 1
    fi
    options+=", '$option'"
done

if [[ ${PPBL_REPLICA_SKIP_BUILD:-0} != 1 ]]; then
    "${compose[@]}" build db
fi
"${compose[@]}" up -d --wait db standby
"${compose[@]}" exec -T -u root db chown postgres:postgres /parity-data
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres <<'SQL'
CREATE EXTENSION pg_bulkload;
CREATE EXTENSION amcheck;
CREATE SCHEMA replica_test;
CREATE TABLE replica_test.data (id bigint PRIMARY KEY, payload text, bucket integer);
ALTER TABLE replica_test.data ALTER COLUMN payload SET STORAGE EXTERNAL;
CREATE INDEX data_bucket ON replica_test.data (bucket);
INSERT INTO replica_test.data VALUES (-1, 'seed', 0);
CREATE FUNCTION replica_test.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
COPY (SELECT i, repeat(md5(i::text), 300), i % 7 FROM generate_series(1, 1000) i)
    TO '/parity-data/replica.csv' WITH (FORMAT csv);
SQL
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /parity-data/replica.csv
"${compose[@]}" exec -T -u root standby install -d -o postgres -g postgres -m 0700 /var/lib/postgresql/18/docker
"${compose[@]}" exec -T -u postgres standby pg_basebackup -h db -U postgres -D /var/lib/postgresql/18/docker -R -X stream
"${compose[@]}" exec -T -u postgres standby pg_ctl -D /var/lib/postgresql/18/docker -l /var/lib/postgresql/standby.log -o '-c max_worker_processes=32' -w start

if [[ ${PPBL_REPLICA_PREVACUUM:-0} == 1 ]]; then
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
        -c "BEGIN; SELECT count FROM replica_test.load(ARRAY[$options]); ROLLBACK;" -c "VACUUM $target;"
fi
if [[ ${PPBL_REPLICA_FRESH:-0} == 1 ]]; then
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c "BEGIN; CREATE TABLE $target (id bigint PRIMARY KEY, payload text, bucket integer); ALTER TABLE $target ALTER COLUMN payload SET STORAGE EXTERNAL; CREATE INDEX fresh_bucket ON $target (bucket); INSERT INTO $target VALUES (-1, 'seed', 0); SELECT count FROM replica_test.load(ARRAY[$options]); COMMIT;"
elif [[ ${PPBL_REPLICA_TRUNCATE:-0} == 1 ]]; then
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c "BEGIN; TRUNCATE $target; INSERT INTO $target VALUES (-1, 'seed', 0); SELECT count FROM replica_test.load(ARRAY[$options]); COMMIT;"
else
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c "SELECT count FROM replica_test.load(ARRAY[$options]);"
fi
if [[ ${PPBL_REPLICA_CRASH_PRIMARY:-0} == 1 ]]; then
    "${compose[@]}" kill -s SIGKILL db
    "${compose[@]}" up -d --wait db
fi
lsn=$("${compose[@]}" exec -T -u postgres db psql -X -At -v ON_ERROR_STOP=1 -d postgres -c 'SELECT pg_current_wal_flush_lsn();')
wait_replay "$lsn"

query="SET enable_indexscan=off; SET enable_indexonlyscan=off; SET enable_bitmapscan=off; SELECT count(*), count(DISTINCT id), count(*) FILTER (WHERE (id = -1 AND payload = 'seed' AND bucket = 0) OR (id BETWEEN 1 AND 1000 AND payload = repeat(md5(id::text), 300) AND bucket = id % 7)), sum(id) FROM $target;"
standby=$("${compose[@]}" exec -T -u postgres standby psql -X -qAt -v ON_ERROR_STOP=1 -d postgres -c "$query")
"${compose[@]}" exec -T -u postgres standby pg_ctl -D /var/lib/postgresql/18/docker -m immediate -w stop
"${compose[@]}" exec -T -u postgres standby pg_ctl -D /var/lib/postgresql/18/docker -l /var/lib/postgresql/standby.log -o '-c max_worker_processes=32' -w start
wait_replay "$lsn"
restarted=$("${compose[@]}" exec -T -u postgres standby psql -X -qAt -v ON_ERROR_STOP=1 -d postgres -c "$query")
"${compose[@]}" exec -T -u postgres standby psql -X -v ON_ERROR_STOP=1 -v target="$target" -d postgres <<'SQL'
SELECT set_config('replica_test.target', :'target', false);
DO $$ DECLARE target regclass := current_setting('replica_test.target')::regclass; toast_oid oid; idx regclass; toast_rows bigint; BEGIN
    IF EXISTS (SELECT FROM verify_heapam(target)) THEN
        RAISE EXCEPTION 'heap verification failed';
    END IF;
    SELECT reltoastrelid INTO toast_oid FROM pg_class WHERE oid = target;
    EXECUTE format('SELECT count(*) FROM %s', toast_oid::regclass) INTO toast_rows;
    IF toast_rows = 0 THEN
        RAISE EXCEPTION 'fixture did not create TOAST rows';
    END IF;
    IF EXISTS (SELECT FROM verify_heapam(toast_oid::regclass)) THEN
        RAISE EXCEPTION 'toast verification failed';
    END IF;
    FOR idx IN SELECT indexrelid FROM pg_index WHERE indrelid IN (target, toast_oid) LOOP
        PERFORM bt_index_check(idx, true);
    END LOOP;
END $$;
SQL
primary=$("${compose[@]}" exec -T -u postgres db psql -X -qAt -v ON_ERROR_STOP=1 -d postgres -c "$query")
printf 'primary=%s standby=%s restarted=%s replayed_through=%s\n' "$primary" "$standby" "$restarted" "$lsn"
if [[ $primary != "$expected" || $standby != "$primary" || $restarted != "$standby" ]]; then
    exit 1
fi
