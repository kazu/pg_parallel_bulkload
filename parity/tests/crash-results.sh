#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/../.."
baseline=tmp/t2-results/crash-probe/results.csv
before=$(stat -c %Y "$baseline")
PARITY_LOADER=/opt/pg_bulkload/bin/pg_bulkload \
    bash "${PARITY_CRASH_RUNNER:-parity/crash.sh}" --probe
[[ $(stat -c %Y "$baseline") == "$before" ]]
awk -F, 'NR>1 {n++; if ($8!=1 || $9!=0 || $10!="SAME") exit 1} END {if (n!=4) exit 1}' \
    tmp/t2-results/crash-candidate-probe/comparison.csv
awk -F, 'BEGIN {OFS=","} NR==2 {$7=3} {print}' \
    tmp/t2-results/crash-candidate-probe/results.csv > tmp/t2-crash-invalid.csv
awk -f parity/compare-crash.awk "$baseline" tmp/t2-crash-invalid.csv > tmp/t2-crash-invalid-comparison.csv
awk -F, 'NR==2 {if ($8!=1 || $9!=0 || $10!="DIFFERENT_OR_MISSING") exit 1}' \
    tmp/t2-crash-invalid-comparison.csv
