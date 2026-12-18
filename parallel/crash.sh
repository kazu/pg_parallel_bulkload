#!/usr/bin/env bash
# pg_bulkload's crash matrix (parity/crash.sh) run against ppbl: the same
# stages, victims and checks, in the T4 container, with the server function
# swapped to ppbl_load by parity/ppbl-loader.sh.  The pause moves into a
# PARALLEL SAFE FILTER, so the process found sleeping is the load worker that
# holds the first row and writes the heap; the heap stage stops it at
# flush_extent (write_blocks is inlined into it).  Results land in
# tmp/t4-results/crash-candidate[-probe]/, compared with T2's baseline.
set -euo pipefail
cd "$(dirname "$0")/.."
export PARITY_PROJECT=ppbl-t4 PARITY_COMPOSE=docker/parallel/compose.yaml PARITY_RESULTS=tmp/t4-results
export PARITY_LOADER=/parity/ppbl-loader.sh PARITY_PREPARE=/parallel/crash-prepare.sql
export PARITY_PAUSE=parity.pause_first_safe PARITY_HEAP_BREAK=flush_extent
export PARITY_INDEX_BREAK=ppbl::link::join PARITY_INDEX_IGNORE=1
# the recovery before the restart: ppbl -r (ring/src/recovery.rs), not pg_bulkload -r
export PARITY_RECOVERY=ppbl
exec bash parity/crash.sh "$@"
