#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
project="ppbl-unlogged-$$"
export PPBL_GATE_IMAGE=${PPBL_UNLOGGED_IMAGE:-ppbl-unlogged:0}
compose=(docker compose -p "$project" -f docker/parallel/compose.yaml -f docker/parallel/unlogged-compose.yaml)
cleanup() {
    local status=$?
    trap - EXIT
    if [[ $status != 0 ]]; then
        "${compose[@]}" logs --no-color db >&2 || true
    fi
    "${compose[@]}" down -v || status=1
    exit "$status"
}
trap cleanup EXIT
if [[ ${PPBL_UNLOGGED_SKIP_BUILD:-0} != 1 ]]; then
    "${compose[@]}" build db
fi
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u root db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres <<'SQL'
CREATE EXTENSION pg_bulkload;
CREATE EXTENSION amcheck;
CREATE UNLOGGED TABLE test_default (id bigint, payload text);
CREATE UNLOGGED TABLE test_upstream (LIKE test_default);
ALTER TABLE test_default ALTER COLUMN payload SET STORAGE EXTERNAL;
ALTER TABLE test_upstream ALTER COLUMN payload SET STORAGE EXTERNAL;
CREATE INDEX ON test_default (id);
CREATE INDEX ON test_upstream (id);
CREATE FUNCTION load_unlogged(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
COPY (SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 1000) i)
    TO '/bench-data/unlogged.csv' WITH (FORMAT csv);
SQL
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /bench-data/unlogged.csv
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres <<'SQL'
SELECT count FROM load_unlogged(ARRAY['INPUT=/bench-data/unlogged.csv.seek.zst',
    'OUTPUT=test_default', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/unlogged.csv',
    'OUTPUT=test_upstream', 'TYPE=CSV', 'WRITER=DIRECT']);
DO $$ BEGIN
    IF (SELECT count(*) FROM test_default) <> 1000
       OR (SELECT count(*) FROM test_upstream) <> 1000 THEN
        RAISE EXCEPTION 'unlogged load did not write all rows';
    END IF;
END $$;
SQL
"${compose[@]}" kill -s SIGKILL db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres <<'SQL'
DO $$ BEGIN
    IF (SELECT count(*) FROM test_default) <> 0
       OR (SELECT count(*) FROM test_upstream) <> 0 THEN
        RAISE EXCEPTION 'unlogged relation was not reset after crash';
    END IF;
END $$;
SELECT bt_index_check('test_default_id_idx');
SELECT bt_index_check('test_upstream_id_idx');
SQL
