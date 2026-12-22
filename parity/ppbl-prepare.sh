#!/usr/bin/env bash
# The PARITY_PREPARE_LOADER of bench/scale.nu and parity/integrity-run.nu for
# ppbl: before a candidate case the server function is ppbl_load, before a
# baseline case pg_bulkload's own again, outside the timed command
# (ppbl-loader.sh then skips its own swap, told by PPBL_LIBRARY_PREPARED).
set -euo pipefail
ulimit -v 4194304
role=$1
script=/parity/ppbl-restore.sql
[[ $role == baseline ]] || script=/parity/ppbl-swap.sql
psql -X -q -v ON_ERROR_STOP=1 -d "${PGDATABASE:-postgres}" -f "$script"
