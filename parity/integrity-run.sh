#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
compose=(docker compose -p "${PARITY_PROJECT:-ppbl-t2}" -f "${PARITY_COMPOSE:-docker/parity/compose.yaml}")
export PARITY_RESULTS=${PARITY_RESULTS:-tmp/t2-results}
destination=$PARITY_RESULTS/integrity
mkdir -p "$destination"
printf 'kind,writer,warm,role,exit,classification\n' > "$destination/results.csv"
failed=0
for kind in ordinary include; do
    for writer in DIRECT BUFFERED; do
        for warm in cold warm; do
            for role in baseline candidate; do
                name=$kind-$writer-$warm-$role
                [[ -z ${PARITY_PREPARE_LOADER:-} ]] || "${compose[@]}" exec -T -u postgres db "$PARITY_PREPARE_LOADER" "$role"
                started=$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)
                set +e
                "${compose[@]}" exec -T -u postgres -e PARITY_LOADER -e PPBL_LIBRARY_PREPARED="${PARITY_PREPARE_LOADER:+1}" db timeout 45s \
                    bash /parity/integrity.sh "$kind" "$writer" "$warm" "$role" > "$destination/$name-run.log" 2>&1
                status=$?
                set -e
                container=$("${compose[@]}" ps -aq db)
                if [[ $(docker inspect -f '{{.State.Running}}' "$container") == false ]]; then
                    docker logs --since "$started" "$container" > "$destination/$name-server.log" 2>&1
                    bash parity/restart.sh > "$destination/$name-restart.log" 2>&1
                    container=$("${compose[@]}" ps -aq db)	# the restart may recreate it
                fi
                mkdir -p "$destination/$kind-$writer-$warm"
                docker cp "$container:/parity-data/integrity/$kind-$writer-$warm/." "$destination/$kind-$writer-$warm/"
                if classification=$(bash parity/classify-integrity.sh "$kind" "$writer" "$warm" "$role" "$status"); then
                    :
                else
                    failed=$((failed+1))
                fi
                printf '%s,%s,%s,%s,%s,%s\n' "$kind" "$writer" "$warm" "$role" "$status" "$classification" >> "$destination/results.csv"
            done
        done
    done
done
[[ $failed == 0 ]]
