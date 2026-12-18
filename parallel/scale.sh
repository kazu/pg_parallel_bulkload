#!/usr/bin/env bash
# T1's CPU-budget bench (bench/scale.sh) with ppbl as the candidate: the three
# T1 tables, CPU limits 1/2/4/8/16, three repeats, baseline and candidate
# alternating, in the T4 container with the server function swapped to
# ppbl_load by parity/ppbl-loader.sh, which also sets PARALLEL_WORKERS to the
# CPU budget.  BENCH_WRITER=buffered measures WRITER = BUFFERED on both sides.
# Results land in tmp/t4-results/bench/<suite>/ with the container's log, where
# every load left its per-stage line ("ppbl load: ...").
set -euo pipefail
cd "$(dirname "$0")/.."
export PARITY_PROJECT=ppbl-t4 PARITY_COMPOSE=docker/parallel/compose.yaml PARITY_RESULTS=tmp/t4-results
export PARITY_LOADER=/parity/ppbl-loader.sh PARITY_PREPARE_LOADER=/parity/ppbl-prepare.sh
exec bash bench/scale.sh "$@"
