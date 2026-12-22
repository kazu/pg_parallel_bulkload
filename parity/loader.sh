#!/usr/bin/env bash
# Retained for functional regression entrypoints; measured loads use loader.nu.
set -euo pipefail
ulimit -v 4194304
command=("${PARITY_LOADER:-/usr/lib/postgresql/18/bin/pg_bulkload}")
if [[ -n ${PARITY_WORKERS_FLAG:-} ]]; then
    command+=("$PARITY_WORKERS_FLAG" "${PARITY_WORKERS:?}")
fi
exec "${command[@]}" "$@"
