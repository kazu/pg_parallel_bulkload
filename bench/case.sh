#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
kind=$1
loader=$2
stage=$3
repeat=$4
case "$kind" in
    narrow|toast|indexes|duplicate_old|duplicate_new|check|filter|special|collation|fixed|tbl) ;;
    *) exit 2 ;;
esac
case "$loader" in direct|parallel|buffered|copy_indexed|copy_build) ;; *) exit 2 ;; esac
case "$stage" in 0|1|2|3|4) ;; *) exit 2 ;; esac
psql=(psql -X -v ON_ERROR_STOP=1 -d postgres)
wal=$("${psql[@]}" -Atc 'SHOW wal_level')
suite=${BENCH_SUITE:-baseline}
destination=/bench-data/results/$suite/$wal-$kind-$loader-$stage-$repeat
mkdir -p "$destination"
record_failure() {
    local status=$?
    # the CPU sampler, should the script leave before it stops it
    [[ -z ${sampler:-} ]] || kill "$sampler" 2> /dev/null || true
    if [[ $status != 0 && ! -f $destination/result.csv ]]; then
        local seconds=0
        [[ ! -f $destination/load.seconds ]] || read -r seconds < "$destination/load.seconds"
        printf '%s,%s,%s,%s,%s,error_%s,%s,0,0,0,0,0\n' \
            "$wal" "$kind" "$loader" "$stage" "$repeat" "$status" "$seconds" \
            > "$destination/result.csv"
    fi
}
trap record_failure EXIT
data_kind=csv
[[ $kind != toast ]] || data_kind=toast
[[ $kind != fixed ]] || data_kind=fixed
[[ $kind != duplicate_* ]] || data_kind=duplicate
[[ $kind != tbl ]] || data_kind=tbl
# BENCH_INPUT_SUFFIX picks the plain file (.data) or its seek.zst (bench/prepare.sh)
input=/bench-data/$data_kind-input${BENCH_INPUT_SUFFIX:-.data}
[[ $kind != tbl || $input != *.seek.zst ]] || input=/bench-data/tbl-input.tbl.seek.zst
test -s "$input"
if [[ -f $destination/result.csv ]]; then
    cmp /bench-data/$data_kind-input.ready "$destination/input.ready"
    cat "$destination/result.csv"
    IFS=, read -ra fields < "$destination/result.csv"
    [[ ${fields[5]} == ok ]]
    exit
fi
cp /bench-data/$data_kind-input.ready "$destination/input.ready"
"${psql[@]}" -v kind="$kind" -f /bench/schema.sql > "$destination/setup.log" 2>&1
columns='seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540'
[[ $kind != toast ]] || columns+=',body,blob'
for ((seed=1; seed<=stage; ++seed)); do
    seed_kind=csv
    [[ $kind != toast ]] || seed_kind=toast
    /bench-data/generate "$seed_kind" "$(cat /bench-data/input.bytes)" "$((-seed * 1000000000))" \
        2> "$destination/seed$seed.meta" |
        "${psql[@]}" -c "COPY bench.packed FROM STDIN WITH (FORMAT csv)" \
        >> "$destination/setup.log" 2>&1
done
existing_rows=$("${psql[@]}" -Atc 'SELECT count(*) FROM bench.packed')
printf '%s\n' "$existing_rows" > "$destination/existing.rows"
"${psql[@]}" -Atc "SELECT pg_total_relation_size('bench.packed')" > "$destination/existing.bytes"
"${psql[@]}" -c CHECKPOINT >> "$destination/setup.log" 2>&1
/bench-data/generate evict "$input"
fincore "$input" > "$destination/input-cache.txt"
wal_before=$("${psql[@]}" -Atc 'SELECT wal_bytes::numeric FROM pg_stat_wal')
cat /sys/fs/cgroup/io.stat > "$destination/load-io-before"
cat /sys/fs/cgroup/cpu.stat > "$destination/load-cpu-before"
cat /proc/stat > "$destination/load-stat-before"	# every core of the machine
# the container's CPU through the load, every 0.1 s: "<epoch seconds> <usage_usec>"
while :; do
    read -r _ usage < /sys/fs/cgroup/cpu.stat
    printf '%s %s\n' "$EPOCHREALTIME" "$usage"
    sleep 0.1
done > "$destination/load-cpu-samples" &
sampler=$!
if [[ $loader == copy_* ]]; then
    command=("${psql[@]}" -At -v kind="$kind" -v loader="$loader" -v input="$input"
             -f /bench/copy.sql)
else
    writer=DIRECT
    multi=NO
    [[ $loader != buffered ]] || writer=BUFFERED
    [[ $loader != parallel ]] || multi=YES
    control=$destination/load.ctl
    control_input=$input
    if [[ $input == *.seek.zst && ${BENCH_LOADER:-pg_bulkload} == pg_bulkload ]]; then
        # pg_bulkload itself reads the seek.zst through zstd -dc and a FIFO
        control_input=$destination/input.fifo
        rm -f "$control_input"
        mkfifo "$control_input"
        zstd -dc "$input" > "$control_input" &
        pipe_pid=$!
    fi
    printf 'INPUT=%s\nOUTPUT=bench.packed\nWRITER=%s\nMULTI_PROCESS=%s\n' \
        "$control_input" "$writer" "$multi" > "$control"
    if [[ $kind == fixed ]]; then
        printf 'TYPE=BINARY\nPRESERVE_BLANKS=NO\nCOL=CHAR(20)\nCOL=CHAR(19)\nCOL=CHAR(15)\nCOL=CHAR(14)\nCOL=CHAR(20)\nCOL=CHAR(11)\nCOL=CHAR(10)\nCOL=CHAR(10)\nCOL=CHAR(10)\nCOL=CHAR(60)\nCOL=CHAR(192)\nCOL=CHAR(540)\n' >> "$control"
    elif [[ $kind == tbl ]]; then
        printf 'TYPE=CSV\nDELIMITER=|\n' >> "$control"
    else
        printf 'TYPE=CSV\n' >> "$control"
    fi
    [[ $kind != check ]] || printf 'CHECK_CONSTRAINTS=YES\n' >> "$control"
    [[ ${BENCH_TRUNCATE:-0} == 0 ]] || printf 'TRUNCATE=YES\n' >> "$control"
    [[ $kind != filter ]] || printf 'FILTER=bench.apply_filter(bigint,timestamp,varchar,varchar,varchar,integer,integer,integer,integer,varchar,varchar,varchar)\n' >> "$control"
    if [[ $kind == duplicate_* ]]; then
        printf 'DUPLICATE_ERRORS=INFINITE\nON_DUPLICATE_KEEP=%s\n' \
            "${kind#duplicate_}" >> "$control"
    fi
    command=("${BENCH_LOADER:-pg_bulkload}" -d postgres "$control" -l "$destination/load.log"
             -P "$destination/parse.bad" -u "$destination/duplicate.bad")
fi
if [[ ${MEASURE_PROFILE:-0} == 1 ]]; then
    touch "$destination/load.ready"
    while [[ ! -f $destination/load.go ]]; do sleep 0.05; done
fi
set +e
started=$EPOCHREALTIME
"${command[@]}" \
    > "$destination/load.stdout" 2> "$destination/load.stderr"
status=$?
finished=$EPOCHREALTIME
kill "$sampler" 2> /dev/null || true
wait "$sampler" 2> /dev/null || true
sampler=
if [[ -n ${pipe_pid:-} ]]; then
    kill "$pipe_pid" 2> /dev/null || true
    wait "$pipe_pid" 2> /dev/null || true
    rm -f "$control_input"
fi
awk -v start="$started" -v finish="$finished" 'BEGIN {printf "%.6f\n", finish-start}' > "$destination/load.seconds"
set -e
printf '%s\n' "$status" > "$destination/load.exit"
if [[ ${MEASURE_PROFILE:-0} == 1 ]]; then
    touch "$destination/load.done"
    while [[ ! -f $destination/profile.done ]]; do sleep 0.05; done
fi
if [[ $status == 3 && $kind == duplicate_* && ! -s $destination/parse.bad ]]; then
    status=0
fi
cat /sys/fs/cgroup/io.stat > "$destination/load-io-after"
cat /proc/stat > "$destination/load-stat-after"	# per-core busy over the load: parallel/procstat.nu
cat /sys/fs/cgroup/cpu.stat > "$destination/load-cpu-after"	# usage_usec / load.seconds = cores busy
wal_after=$("${psql[@]}" -Atc 'SELECT wal_bytes::numeric FROM pg_stat_wal')
if [[ $status != 0 ]]; then
    printf '%s,%s,%s,%s,%s,failed_%s,%s,0,0,0,0,0\n' \
        "$wal" "$kind" "$loader" "$stage" "$repeat" "$status" "$(cat "$destination/load.seconds")" \
        > "$destination/result.csv"
    cat "$destination/result.csv"
    exit 1
fi
source_rows=$(awk 'NR == 1 {sub("rows=", "", $1); print $1}' /bench-data/$data_kind-input.meta)
cat /sys/fs/cgroup/io.stat > "$destination/vacuum-io-before"
/usr/bin/time -f '%e' -o "$destination/vacuum.seconds" "${psql[@]}" \
    -c 'VACUUM (FREEZE, ANALYZE) bench.packed' -c CHECKPOINT > "$destination/vacuum.log" 2>&1
cat /sys/fs/cgroup/io.stat > "$destination/vacuum-io-after"
bytes=$(stat -c %s "$input")
size=$("${psql[@]}" -Atc "SELECT pg_total_relation_size('bench.packed')")
printf '%s,%s,%s,%s,%s,ok,%s,%s,%s,%s,%s,%s\n' \
    "$wal" "$kind" "$loader" "$stage" "$repeat" "$(cat "$destination/load.seconds")" \
    "$source_rows" "$bytes" "$((wal_after - wal_before))" "$size" \
    "$(cat "$destination/vacuum.seconds")" > "$destination/result.csv"
cat "$destination/result.csv"
