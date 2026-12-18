#!/usr/bin/env bash
# oid-wrap.sh <PARALLEL_WORKERS>: one default DIRECT load whose new TOAST
# values straddle a wraparound of the cluster's OID counter (git_task 025).
# A FILTER holds the load on an advisory lock at row 1000, other sessions
# advance the counter once around with pg_nextoid, then the load goes on
# (oid-wrap-load.sh, run in the container).  Not part of run.sh: one run takes
# about 15 minutes on evo-x2.
# Exit 0: green (the load committed, its chunk_ids are distinct and every value
# reads back); 1: red (23505 on the TOAST index, or chunk_ids shared);
# 2: the run itself failed.
set -uo pipefail
ulimit -v 4194304
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/.."
workers=${1:?usage: oid-wrap.sh PARALLEL_WORKERS}
project=${PPBL_OID_WRAP_PROJECT:-ppbl-oid-wrap-$$}
export PPBL_GATE_IMAGE=${PPBL_OID_WRAP_IMAGE:-ppbl-oid-wrap:0}
compose=(docker compose -p "$project" -f docker/parallel/compose.yaml -f docker/parallel/oid-wrap-compose.yaml)
cleanup() {
    local status=$?
    trap - EXIT
    "${compose[@]}" logs --no-color db 2>&1 | grep -E 'ERROR|DETAIL|FATAL|PANIC' | tail -20
    "${compose[@]}" down -v || status=2
    exit "$status"
}
trap cleanup EXIT
if [[ ${PPBL_OID_WRAP_SKIP_BUILD:-0} != 1 ]]; then
    "${compose[@]}" build db || exit 2
fi
"${compose[@]}" up -d --wait db || exit 2
"${compose[@]}" exec -T db bash -s -- "$workers" < "$here/oid-wrap-load.sh"
