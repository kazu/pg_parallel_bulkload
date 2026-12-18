#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
project="ppbl-prepared-$$"
export PPBL_GATE_IMAGE=${PPBL_PREPARED_IMAGE:-ppbl-prepared:0}
compose=(docker compose -p "$project" -f docker/parallel/compose.yaml -f docker/parallel/unlogged-compose.yaml)
cleanup() {
    local status=$?
    trap - EXIT
    if [[ $status != 0 ]]; then "${compose[@]}" logs --no-color db >&2 || true; fi
    "${compose[@]}" down -v || status=1
    exit "$status"
}
trap cleanup EXIT
if [[ ${PPBL_PREPARED_SKIP_BUILD:-0} != 1 ]]; then "${compose[@]}" build db; fi
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c \
    'ALTER SYSTEM SET max_prepared_transactions = 10'
"${compose[@]}" restart db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u root db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres <<'SQL'
COPY (SELECT i::bigint, timestamp '2000-01-01', i::text, (i % 10)::int
      FROM generate_series(1, 1000) i) TO '/bench-data/sample-input.data' WITH (FORMAT csv);
SQL
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /bench-data/sample-input.data
"${compose[@]}" exec -T -u postgres db mv /bench-data/sample-input.data.seek.zst /bench-data/sample-input.seek.zst
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
    -f /opt/ppbl/loader/tests/truncate_rollback.sql
for decision in ROLLBACK COMMIT; do
    expected=1000
    [[ $decision != COMMIT ]] || expected=250
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
        -f /opt/ppbl/loader/tests/prepared_crash.sql
    "${compose[@]}" kill -s SIGKILL db
    "${compose[@]}" up -d --wait db
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
        -v decision="$decision" -v expected="$expected" -f /opt/ppbl/loader/tests/prepared_crash_check.sql
done
