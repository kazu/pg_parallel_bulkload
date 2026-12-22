#!/usr/bin/env bash
# Functional regression setup; use parity/run.nu for the full measured gate.
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
compose=(docker compose -p ppbl-t2 -f docker/parity/compose.yaml)
export WAL_LEVEL=minimal
export PARITY_LOADER=${PARITY_LOADER:-/usr/lib/postgresql/18/bin/pg_bulkload}
destination=tmp/t2-results
mkdir -p "$destination"
finish() {
    local status=$?
    trap - EXIT
    "${compose[@]}" stop -t 5 db
    container=$("${compose[@]}" ps -aq db)
    docker cp "$container:/parity-data/." "$destination/"
    exit "$status"
}
trap finish EXIT
docker compose -p ppbl-t2-base -f docker/bench/compose.yaml build db
"${compose[@]}" build db
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T db chown postgres:postgres /parity-data /bench-data
"${compose[@]}" exec -T -u postgres db bash -c \
    '{ uname -a; postgres --version; pg_bulkload --version; cat /sys/fs/cgroup/cpu.max /sys/fs/cgroup/memory.max; sha256sum /parity/*.sh /parity/*.sql /parity/*.awk /parity/allowlist.tsv; } > /parity-data/manifest.txt'
failures=0
for step in selftest; do
    if ! "${compose[@]}" exec -T -u postgres -e PARITY_LOADER db timeout 180s bash "/parity/$step.sh"; then
        failures=$((failures+1))
    fi
done
if ! bash parity/crash.sh; then failures=$((failures+1)); fi
[[ $failures == 0 ]]
