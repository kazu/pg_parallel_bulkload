#!/bin/sh
set -eu

project=ppbl-050-pg19-regression
compose_file=docker/parallel/compose.yaml
export PPBL_GATE_IMAGE=${PPBL_GATE_IMAGE:-ppbl-050-pg19:dev}
started=$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)

docker compose -p "$project" -f "$compose_file" up -d --no-build --force-recreate --wait db
docker compose -p "$project" -f "$compose_file" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -c \
    "COPY (SELECT g, 'label-' || g FROM generate_series(1, 256) AS g) TO '/tmp/ppbl-pg19-regression.csv' WITH (FORMAT csv)"
docker compose -p "$project" -f "$compose_file" exec -T -u postgres db \
    seekzstdsep convert -c 4 -k /tmp/ppbl-pg19-regression.csv /tmp/ppbl-pg19-regression.csv.seek.zst
docker compose -p "$project" -f "$compose_file" exec -T -u postgres db \
    psql -X -v ON_ERROR_STOP=1 -f /parallel/pg19-regression.sql
docker compose -p "$project" -f "$compose_file" exec -T -u postgres db \
    psql -X -v ON_ERROR_STOP=1 -f /opt/ppbl/loader/tests/function_toast_contract.sql
container=$(docker compose -p "$project" -f "$compose_file" ps -q db)
docker compose -p "$project" -f "$compose_file" kill -s INT db
docker wait "$container"
docker compose -p "$project" -f "$compose_file" start --wait db
docker compose -p "$project" -f "$compose_file" exec -T -u postgres db \
    psql -X -v ON_ERROR_STOP=1 -f /parallel/pg19-regression-check.sql
logs=$(docker compose -p "$project" -f "$compose_file" logs --no-color --since "$started" db)
if ! printf '%s\n' "$logs" | grep -Eq 'ppbl load: 4 workers, 256 rows; frames ([2-9]|[1-9][0-9]+) .*runs [0-9]+\.\.([2-9]|[1-9][0-9]+), jobs ([4-9]|[1-9][0-9]+)'; then
    printf '%s\n' 'DIRECT did not distribute multiple runs across all four workers' >&2
    exit 1
fi
case "$logs" in
    *'xlog flush request'*|*'FATAL:'*)
        printf '%s\n' "$logs" >&2
        exit 1
        ;;
esac
