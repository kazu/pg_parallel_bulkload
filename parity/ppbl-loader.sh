#!/usr/bin/env bash
# Retained for functional regression entrypoints; measured loads use ppbl-loader.nu.
# PARITY_LOADER candidate: pg_bulkload's own CLI, with the server function it
# calls, pgbulkload.pg_bulkload(text[]), replaced by ppbl_load in the target
# database for the load and put back afterwards, so a baseline run in the same
# database still measures pg_bulkload.  The CLI, its control files and its
# output stay the same, so the regression harness compares ppbl against
# pg_bulkload's expected output.  PPBL_LIBRARY_PREPARED=1 (the
# PARITY_PREPARE_LOADER of bench/scale.nu or parity/integrity-run.nu did the
# swap outside the timed command) skips both.
set -euo pipefail
ulimit -v 4194304
dbname=${PGDATABASE:-postgres}
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
    case ${args[i]} in
        -d) dbname=${args[i+1]} ;;
        --dbname=*) dbname=${args[i]#--dbname=} ;;
    esac
done
swap_log=${PPBL_SWAP_LOG:-/tmp/ppbl-swap.log}
swap() {
    # any failure must not pass silently, or the run would compare pg_bulkload with itself
    if ! psql -X -q -v ON_ERROR_STOP=1 -d "$dbname" -f "/parity/ppbl-$1.sql" >> "$swap_log" 2>&1; then
        echo "ppbl-loader.sh: could not $1 pgbulkload.pg_bulkload in $dbname (see $swap_log)" >&2
        exit 1
    fi
}
# the bench's CPU budget (bench/scale.nu) becomes the load's parallelism
if [[ -n ${PARITY_WORKERS:-} && -z ${PARITY_WORKERS_FLAG:-} ]]; then
    args+=(-o "PARALLEL_WORKERS=$PARITY_WORKERS")
fi
for option in ${PARITY_LOADER_OPTS:-}; do	# e.g. EXTENT_BLOCKS=128, for a measurement
    args+=(-o "$option")
done
if [[ -n ${PPBL_LIBRARY_PREPARED:-} ]]; then
    exec /usr/lib/postgresql/18/bin/pg_bulkload "${args[@]}"
fi
swap swap
status=0
/usr/lib/postgresql/18/bin/pg_bulkload "${args[@]}" || status=$?
swap restore
exit $status
