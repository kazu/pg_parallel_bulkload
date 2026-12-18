#!/usr/bin/env bash
# T2's integrity checks (parity/integrity-run.sh) with ppbl as the candidate:
# DIRECT and BUFFERED, cold and warm indexes, with and without INCLUDE, the
# baseline load's contents as the reference, in the T4 container with the
# server function set for each run's role by parity/ppbl-prepare.sh before the
# run.  Results land in tmp/t4-results/integrity/.
set -euo pipefail
cd "$(dirname "$0")/.."
export PARITY_PROJECT=ppbl-t4 PARITY_COMPOSE=docker/parallel/compose.yaml PARITY_RESULTS=tmp/t4-results
export PARITY_LOADER=/parity/ppbl-loader.sh PARITY_PREPARE_LOADER=/parity/ppbl-prepare.sh
docker compose -p "$PARITY_PROJECT" -f "$PARITY_COMPOSE" up -d --wait db	# a bench before this leaves it stopped
exec bash parity/integrity-run.sh "$@"
