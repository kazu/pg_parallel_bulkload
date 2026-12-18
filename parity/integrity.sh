#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
kind=$1 writer=$2 warm=$3 role=$4
psql=(psql -X -v ON_ERROR_STOP=1 -d postgres)
destination=/parity-data/integrity/$kind-$writer-$warm
mkdir -p "$destination"
prefix=$destination/$role
rm -f "$prefix-contents.csv" "$prefix-vacuum.wal" "$prefix-bad.diff" "$prefix-dup.diff" \
    "$prefix-"*.exit "$prefix-check.log" "$prefix-physical.log"
"${psql[@]}" -v kind="$kind" -f /parity/fixtures.sql > "$prefix-setup.log" 2>&1
if [[ $role == candidate && -f $destination/baseline-contents.csv ]]; then
    "${psql[@]}" -c "TRUNCATE parity.reference; COPY parity.reference FROM '$destination/baseline-contents.csv' WITH (FORMAT csv)" >> "$prefix-setup.log" 2>&1
    printf 'baseline\n' > "$prefix-oracle"
else
    "${psql[@]}" -c 'INSERT INTO parity.reference TABLE parity.input_rows' >> "$prefix-setup.log" 2>&1
    printf 'generated input (baseline comparison unavailable if baseline crashes)\n' > "$prefix-oracle"
fi
if [[ $warm == warm ]]; then
    "${psql[@]}" -c 'SET enable_seqscan=off; SELECT id FROM parity.actual ORDER BY id; SELECT label FROM parity.actual ORDER BY label; SELECT lower(label) FROM parity.actual ORDER BY lower(label); SELECT bucket FROM parity.actual WHERE bucket<5 ORDER BY bucket; SELECT bucket,label FROM parity.actual ORDER BY bucket' > "$prefix-warm.log" 2>&1
fi
input=/parity-data/input.csv
# ppbl reads the input's seek.zst only
if [[ $role != baseline ]]; then
    seekzstdsep convert --frame-size 1048576 "$input" > "$prefix-convert.log" 2>&1
    input=$input.seek.zst
fi
printf 'INPUT=%s\nOUTPUT=parity.actual\nTYPE=CSV\nWRITER=%s\nCHECK_CONSTRAINTS=YES\nPARSE_ERRORS=INFINITE\nDUPLICATE_ERRORS=INFINITE\nON_DUPLICATE_KEEP=OLD\n' "$input" "$writer" > "$prefix.ctl"
command=(/usr/lib/postgresql/18/bin/pg_bulkload)
[[ $role == baseline ]] || command=(bash /parity/loader.sh)
set +e
/usr/bin/time -v "${command[@]}" -d postgres "$prefix.ctl" \
    -l "$prefix.log" -P "$prefix.bad" -u "$prefix.dup" > "$prefix.stdout" 2> "$prefix.stderr"
status=$?
printf '%s\n' "$status" > "$prefix-load.exit"
"${psql[@]}" -v target=parity.actual -v reference=parity.reference \
    -f /parity/check.sql > "$prefix-check.log" 2>&1
check=$?
printf '%s\n' "$check" > "$prefix-check.exit"
"${psql[@]}" -v target=parity.actual -f /parity/physical.sql > "$prefix-physical.log" 2>&1
physical=$?
printf '%s\n' "$physical" > "$prefix-physical.exit"
set -e
if [[ $status != 3 ]]; then exit 1; fi
if [[ $role == baseline ]]; then
    "${psql[@]}" -c "COPY (SELECT * FROM parity.actual ORDER BY id) TO '$prefix-contents.csv' WITH (FORMAT csv)" > "$prefix-dump.log" 2>&1
else
    for suffix in bad dup; do
        cmp "$destination/baseline.$suffix" "$prefix.$suffix" > "$prefix-$suffix.diff" 2>&1
    done
fi
cat /sys/fs/cgroup/io.stat > "$prefix-vacuum-io-before"
before=$("${psql[@]}" -Atc 'SELECT pg_current_wal_insert_lsn()')
/usr/bin/time -f '%e' -o "$prefix-vacuum.seconds" "${psql[@]}" \
    -c 'VACUUM (VERBOSE, FREEZE) parity.actual' -c CHECKPOINT > "$prefix-vacuum.log" 2>&1
"${psql[@]}" -Atc "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$before')" > "$prefix-vacuum.wal"
cat /sys/fs/cgroup/io.stat > "$prefix-vacuum-io-after"
[[ $check == 0 && $physical == 0 ]]
