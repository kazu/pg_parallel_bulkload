#!/usr/bin/env bash
# Assert the comparisons in a probe log (loader/tests/direct.sql through
# psql -A -x, one "column|value" per line): check-probe.sh <log> <columns> <pairs>
#  - the log has exactly <columns> columns and <pairs> pgb_<x>/ppbl_<x> pairs:
#    a comparison that itself failed (no row) or an expected error that did
#    not happen (an extra row) changes the count
#  - a count of differences or leftovers is 0: *minus_*, *extra_rows,
#    *missing_rows, *heapam_problems*, leftover_*, dsm_delta*, remaining_workers,
#    bad_rows_after_failed_loads, visible_after_rollback, toast_chunks_after_rollback
#  - a check is t: same_*, errors_in_range, side_effects_in_input_order, *_same_count
#  - an index check returns its one row: *index_check, parent_check
#  - pg_bulkload's and ppbl's counts agree: every pgb_<x> has a ppbl_<x> equal to it
# Prints the violations and fails when there is one, so a wrong row set does
# not pass unnoticed.
set -euo pipefail
awk -F'|' -v columns="$2" -v want_pairs="$3" '
    NF == 2 { v[$1] = $2; order[++n] = $1 }
    END {
        for (i = 1; i <= n; i++) {
            name = order[i]; value = v[name]
            if (name ~ /minus_|_minus$|extra_rows|missing_rows|heapam_problems|^leftover_|^dsm_delta|remaining_workers|bad_rows_after_failed_loads|^visible_after_rollback$|^toast_chunks_after_rollback$/ && value != "0")
                { printf "probe: %s = %s (expected 0)\n", name, value; bad++ }
            else if (name ~ /same_|^errors_in_range$|^side_effects_in_input_order$/ && value != "t")
                { printf "probe: %s = %s (expected t)\n", name, value; bad++ }
            else if (name ~ /index_check$|^parent_check$/ && value != "1")
                { printf "probe: %s = %s (expected 1)\n", name, value; bad++ }
            else if (name ~ /^pgb_/) {
                other = "ppbl_" substr(name, 5)
                if (!(other in v))
                    { printf "probe: %s = %s has no %s\n", name, value, other; bad++ }
                else if (v[other] != value)
                    { printf "probe: %s = %s but %s = %s\n", name, value, other, v[other]; bad++ }
                pairs++
            }
        }
        if (n != columns) { printf "probe: %d columns (expected %d)\n", n, columns; bad++ }
        if (pairs != want_pairs) { printf "probe: %d pgb/ppbl pairs (expected %d)\n", pairs, want_pairs; bad++ }
        if (bad) { printf "probe: %d comparison(s) failed\n", bad; exit 1 }
        printf "probe: comparisons ok (%d columns, %d pgb/ppbl pairs)\n", n, pairs
    }
' "$1"
