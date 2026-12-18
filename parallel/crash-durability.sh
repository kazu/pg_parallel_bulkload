#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
project="ppbl-durability-$$"
export PPBL_GATE_IMAGE=${PPBL_DURABILITY_IMAGE:-ppbl-durability:0}
compose=(docker compose -p "$project" -f docker/parallel/compose.yaml -f docker/parallel/unlogged-compose.yaml)
cleanup() {
    local status=$?
    trap - EXIT
    if [[ $status != 0 ]]; then "${compose[@]}" logs --no-color db >&2 || true; fi
    "${compose[@]}" down -v || status=1
    exit "$status"
}
trap cleanup EXIT
if [[ ${PPBL_DURABILITY_SKIP_BUILD:-0} != 1 ]]; then "${compose[@]}" build db; fi
"${compose[@]}" up -d --wait db
if [[ ${PPBL_DURABILITY_UPDATE:-0} == 1 ]]; then
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
        -c 'ALTER SYSTEM SET full_page_writes = off'
    "${compose[@]}" restart db
    "${compose[@]}" up -d --wait db
fi
"${compose[@]}" exec -T -u root db chown postgres:postgres /bench-data
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
    < loader/tests/crash_durability_setup.sql
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /bench-data/durability.csv
"${compose[@]}" exec -T -u postgres db seekzstdsep convert --frame-size 1048576 /bench-data/durability_large.csv
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
    < loader/tests/crash_durability_load.sql
updated=false
if [[ ${PPBL_DURABILITY_UPDATE:-0} == 1 ]]; then
    updated=true
    "${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
        -c "UPDATE durability_probe.base SET payload=repeat(md5('updated'),300) WHERE id=1000" \
        -c "UPDATE durability_probe.upstream SET payload=repeat(md5('updated'),300) WHERE id=1000"
fi
# Do not read the loaded tables before the crash; hint-bit WAL can hide lost pages.
"${compose[@]}" kill -s SIGKILL db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -v updated="$updated" -d postgres \
    < loader/tests/crash_durability_check.sql
