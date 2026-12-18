#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
kind=$1 writer=$2 warm=$3 role=$4 status=$5
results=${PARITY_RESULTS:-tmp/t2-results}/integrity
if [[ $status == 0 ]]; then printf 'PASS\n'; exit; fi
row=$kind
# a candidate on another path: only a refused include load, after its baseline crashed
[[ $role == candidate && ${PARITY_LOADER:-/usr/lib/postgresql/18/bin/pg_bulkload} != /usr/lib/postgresql/18/bin/pg_bulkload ]] && row=include_refused
if [[ $row == include_refused ]] && { [[ $writer != BUFFERED ]] || ! grep -Eq "^$kind,$writer,$warm,baseline,[0-9]+,KNOWN_BASELINE_INCLUDE_CRASH\$" "$results/results.csv"; }; then
    printf 'FAIL\n'; exit 1
fi
prefix=$results/$kind-$writer-$warm/$role
while IFS=$'\t' read -r allowed expected load logical physical diagnostic reason; do
    [[ $allowed == "$row" && $expected == "$status" ]] || continue
    if [[ $kind == ordinary && -f $prefix-vacuum.wal ]]; then
        [[ $role != baseline || -f $prefix-contents.csv ]] || continue
        [[ $(cat "$prefix-load.exit") == "$load" && $(cat "$prefix-check.exit") == "$logical" && $(cat "$prefix-physical.exit") == "$physical" ]] || continue
        if [[ $role == candidate ]]; then
            [[ -f $prefix-bad.diff && ! -s $prefix-bad.diff && -f $prefix-dup.diff && ! -s $prefix-dup.diff ]] || continue
        fi
        error=$(awk '/ERROR:/ {sub(/^.*ERROR:  /, ""); print}' "$prefix-physical.log")
        [[ $error == "$diagnostic" ]] || continue
        printf 'KNOWN_BASELINE_INDEX_FAILURE\n'; exit
    elif [[ $allowed == include_refused ]]; then
        # the load's ERROR, and the server still up (no log of its stop)
        if [[ ! -e $results/$kind-$writer-$warm-$role-server.log ]] && grep -Fqs "$diagnostic" "$prefix.stderr"; then
            printf 'KNOWN_CANDIDATE_INCLUDE_REFUSED\n'; exit
        fi
    elif [[ $kind == include ]]; then
        server=$results/$kind-$writer-$warm-$role-server.log
        if [[ -f $server ]] && grep -Fq "$diagnostic" "$server"; then
            printf 'KNOWN_BASELINE_INCLUDE_CRASH\n'; exit
        fi
    fi
done < parity/allowlist.tsv
printf 'FAIL\n'
exit 1
