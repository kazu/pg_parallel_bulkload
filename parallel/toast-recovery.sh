#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
export PARITY_PROJECT="ppbl-toast-recovery-$$" PARITY_COMPOSE=docker/parallel/toast-recovery-compose.yaml
export PPBL_GATE_IMAGE=${PPBL_TOAST_RECOVERY_IMAGE:-ppbl-toast-recovery:0}
export PARITY_LOADER=/parity/ppbl-loader.sh PARITY_PREPARE=/parallel/crash-toast-prepare.sql
export PARITY_PAUSE=parity.pause_first_safe PARITY_CRASH_STAGE=precommit
export PARITY_RESULTS=tmp/t7-toast-probe
compose=(docker compose -p "$PARITY_PROJECT" -f "$PARITY_COMPOSE")
cleanup() {
    local status=$?
    trap - EXIT
    if [[ $status != 0 ]]; then "${compose[@]}" logs --no-color db >&2 || true; fi
    "${compose[@]}" down -v || status=1
    exit "$status"
}
trap cleanup EXIT
if [[ ${PPBL_TOAST_RECOVERY_SKIP_BUILD:-0} != 1 ]]; then "${compose[@]}" build db; fi
"${compose[@]}" up -d --wait db
"${compose[@]}" exec -T -u root db chown postgres:postgres /bench-data /parity-data
bash parity/crash.sh --probe
"${compose[@]}" exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres \
    < parity/vacuum-toast-probe.sql
