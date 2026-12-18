#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
destination=/bench-data/results/$1
printf 'wal,kind,loader,stage,repeat,status,load_seconds,source_rows,input_bytes,wal_bytes,relation_bytes,vacuum_seconds\n' > "$destination/results.csv"
find "$destination" -name result.csv -exec cat {} + | sort >> "$destination/results.csv"
awk -F, 'BEGIN {OFS=","; print "wal,kind,loader,stage,n,mean_seconds,min_seconds,max_seconds,rows_per_second,MB_per_second,target_10x_seconds"}
NR>1 && $6=="ok" {k=$1 OFS $2 OFS $3 OFS $4; n[k]++; sum[k]+=$7; rows[k]+=$8; bytes[k]+=$9; if(n[k]==1 || $7<lo[k])lo[k]=$7; if($7>hi[k])hi[k]=$7}
END {for(k in n) print k,n[k],sum[k]/n[k],lo[k],hi[k],rows[k]/sum[k],bytes[k]/sum[k]/1000000,sum[k]/n[k]/10}' \
    "$destination/results.csv" > "$destination/summary.csv"
