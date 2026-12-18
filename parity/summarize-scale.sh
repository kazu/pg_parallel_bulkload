#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
destination=/bench-data/results/$BENCH_SUITE
printf 'candidate=%s\nworkers_flag=%s\nbaseline_workers=1 (upstream DIRECT)\n' \
    "$PARITY_LOADER" "${PARITY_WORKERS_FLAG:-unset (upstream DIRECT: 1 worker at every CPU budget)}" > "$destination/loader-settings.txt"
printf 'cores,role,wal,kind,loader,stage,repeat,status,load_seconds,source_rows,input_bytes,wal_bytes,relation_bytes,vacuum_seconds\n' > "$destination/results.csv"
for cores in 1 2 4 8 16; do
    for role in baseline candidate; do
        for result in "$destination/$cores-$role/"*/result.csv; do
            printf '%s,%s,%s\n' "$cores" "$role" "$(cat "$result")" >> "$destination/results.csv"
        done
    done
done
awk -F, 'BEGIN {OFS=","; print "cores,kind,baseline_n,candidate_n,baseline_seconds,candidate_seconds,speedup,no_regression"}
NR>1 {if($8!="ok") exit 1; k=$1 OFS $4; r=k SUBSEP $2; n[r]++; sum[r]+=$9; keys[k]=1}
END {for(k in keys) {b=k SUBSEP "baseline"; c=k SUBSEP "candidate";
    if(n[b]!=3 || n[c]!=3) exit 1;
    baseline=sum[b]/n[b]; candidate=sum[c]/n[c];
    print k,n[b],n[c],baseline,candidate,baseline/candidate,(candidate<=baseline ? "PASS" : "FAIL")}}' \
    "$destination/results.csv" > "$destination/summary.csv"
