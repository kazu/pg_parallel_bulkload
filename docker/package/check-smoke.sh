#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304

cd "$(dirname "$0")/../.."
project=${PPBL_PACKAGE_PROJECT:-ppbl-050-pg19-package}
compose=(docker compose -p "$project" -f docker/package/compose.yaml)

container=$("${compose[@]}" ps -q smoke)
[[ -n $container ]]
[[ $(docker inspect --format '{{.State.Health.Status}}' "$container") == healthy ]]

logs=$("${compose[@]}" logs --no-color smoke)
[[ $logs == *"received fast shutdown request"* ]]
[[ $logs == *"PostgreSQL init process complete; ready for start up."* ]]
if [[ $logs =~ (FATAL:|PANIC:|request\ to\ flush\ past\ end\ of\ generated\ WAL) ]]; then
    printf '%s\n' "$logs" >&2
    exit 1
fi

rows=$("${compose[@]}" exec -T -u postgres smoke psql -X -v ON_ERROR_STOP=1 -Atqc \
    "SELECT count(*) = 2 AND array_agg(label ORDER BY id) = ARRAY['alpha', 'beta'] FROM ppbl_package_smoke")
[[ $rows == t ]]
"${compose[@]}" exec -T -u postgres smoke psql -X -v ON_ERROR_STOP=1 -Atqc \
    "SELECT bt_index_parent_check('ppbl_package_smoke_pkey', true)"
printf 'PG19 package smoke passed after fast shutdown and restart\n'
