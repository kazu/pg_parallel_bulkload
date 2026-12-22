#!/usr/bin/env bash
set -uo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
log=${CI_LOG:-/dev/stdout}
maximum=0
run() {
    local name=$1 output status
    shift
    output=$(mktemp) || exit 1
    "$@" >"$output" 2>&1
    status=$?
    { printf '===== %s (exit %d) =====\n' "$name" "$status"; cat "$output"; } >>"$log" || exit 1
    rm -f "$output"
    (( status > maximum )) && maximum=$status
    return 0
}
run 'Bash syntax' bash -c 'for source in parity/*.sh parity/tests/*.sh bench/*.sh parallel/*.sh parity/tests/make vendor/pg_bulkload/tests/library/*.sh; do [[ -f $source ]] || continue; bash -n "$source" || exit; done'
run 'Nushell syntax' nu -c 'let scripts = (glob "bench/*.nu" | append (glob "parallel/*.nu") | append (glob "parity/*.nu")); for script in $scripts { if not (nu-check $script) { error make {msg: $"Nushell parse failed: ($script)"} } }'
run 'Parity Compose configuration' docker compose -f docker/parity/compose.yaml config --quiet
run 'Benchmark Compose configuration' docker compose -f docker/bench/compose.yaml config --quiet
run 'Parallel Compose configuration' docker compose -f docker/parallel/compose.yaml config --quiet
run 'PG18 legacy benchmark Compose configuration' env PPBL_PG18_IMAGE=ppbl-ci-pg18:940ca5ff docker compose -f docker/parallel/legacy-pg18-nu-compose.yaml config --quiet
run 'PG18 sort benchmark Compose configuration' docker compose -f docker/parallel/sort-bench-compose.yaml config --quiet
run 'Debian package Compose configuration' docker compose -f docker/package/compose.yaml config --quiet
run 'Committed whitespace' git diff --check "${BASE_REF:-HEAD}" HEAD
run 'Working tree whitespace' git diff --check
if [[ -n ${CI_MAX_FILE:-} ]]; then
    printf '%d\n' "$maximum" >"$CI_MAX_FILE" || exit 1
fi
exit "$maximum"
