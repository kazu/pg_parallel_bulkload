#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
compose=(docker compose -p "${PARITY_PROJECT:-ppbl-t2}" -f "${PARITY_COMPOSE:-docker/parity/compose.yaml}")
container=$("${compose[@]}" ps -aq db)
for ((attempt=0; attempt<100; ++attempt)); do
    [[ $(docker inspect -f '{{.State.Running}}' "$container") == true ]] || break
    sleep 0.1
done
[[ $(docker inspect -f '{{.State.Running}}' "$container") == false ]]
"${compose[@]}" run --rm --no-deps -T -u postgres --entrypoint bash db \
    -c "ulimit -v 4194304; ${PARITY_RECOVERY:-pg_bulkload} -r -D \"\$PGDATA\""
"${compose[@]}" up -d --wait db
