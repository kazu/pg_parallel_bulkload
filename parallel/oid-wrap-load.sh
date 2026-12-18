#!/usr/bin/env bash
# oid-wrap-load.sh <PARALLEL_WORKERS>: the container side of oid-wrap.sh, run
# as root on a fresh cluster (stdin of `docker compose exec -T db bash -s`).
#  1. A load of 2,000 rows, one 9,600-byte EXTERNAL value each, with a FILTER
#     that waits on advisory lock 250025 at row 1000 while a control session
#     holds it.
#  2. Other sessions (OID_WRAP_SESSIONS, 6) advance the OID counter with
#     pg_nextoid to 2^32 - 1, so it wraps to FirstNormalObjectId, short of
#     the counter at the load's start (checked).  Had the load taken its
#     chunk_ids from the counter (GetNewOidWithIndex), the values it takes
#     once it goes on would run into its own earlier ones (RED); it takes
#     them from the OID ring swept from its start (toast_writer.rs), so they
#     do not (GREEN).  pg_nextoid takes exactly one value per call, skipping
#     only OIDs that pg_class already has.
#  3. The control session lets the load go on.
# Prints RED, GREEN or HARNESS on its last line; exits 1, 0 or 2.
set -uo pipefail
ulimit -v 4194304
workers=$1 sessions=${OID_WRAP_SESSIONS:-6}
q() { psql -U postgres -X -q -At -v ON_ERROR_STOP=1 -d postgres -c "$1"; }
nextoid="pg_nextoid('pg_catalog.pg_class'::regclass, 'oid', 'pg_catalog.pg_class_oid_index'::regclass)"
harness() {
    echo "HARNESS: $*"
    exit 2
}
stamp() { echo "[$(date '+%T')] $*"; }
memory() {
    local anon=0 a b
    for b in $(q "SELECT pid FROM pg_stat_activity WHERE application_name IN ('oid-wrap-advance', 'oid-wrap-load') OR backend_type LIKE '%bulkload%'"); do
        a=$(awk '/^RssAnon/ {print $2}' "/proc/$b/status" 2> /dev/null || echo 0)
        ((${a:-0} > anon)) && anon=$a
    done
    echo "memory.current=$(($(cat /sys/fs/cgroup/memory.current) / 1048576)) MiB, largest backend RssAnon=${anon} kB"
}
# advance <calls> <sessions>: pg_nextoid <calls> times, split over <sessions>
advance() {
    local calls=$1 k=$2 per first i p t0 pids=()
    per=$((calls / k))
    first=$((calls - per * (k - 1)))
    t0=$(date +%s)
    for ((i = 0; i < k; ++i)); do
        PGAPPNAME=oid-wrap-advance timeout 1080 psql -U postgres -X -q -At -v ON_ERROR_STOP=1 -d postgres \
            -c "SELECT count($nextoid) FROM (SELECT generate_series(1::bigint, $((i == 0 ? first : per)))) g" > /dev/null &
        pids+=($!)
    done
    while :; do
        local alive=0
        for p in "${pids[@]}"; do kill -0 "$p" 2> /dev/null && alive=1; done
        ((alive)) || break
        if (($(date +%s) - t0 >= 60)); then
            t0=$(date +%s)
            stamp "counter $(q "SELECT $nextoid"), $(memory)"
        fi
        sleep 1
    done
    for p in "${pids[@]}"; do wait "$p" || harness "an advancing session failed (exit $?)"; done
}

stamp "setup: PARALLEL_WORKERS=$workers, $sessions advancing sessions"
chown postgres:postgres /bench-data
psql -U postgres -X -q -v ON_ERROR_STOP=1 -d postgres <<'SQL' || harness "setup failed"
CREATE EXTENSION pg_bulkload;
CREATE EXTENSION amcheck;
CREATE SCHEMA wrap;
CREATE FUNCTION wrap.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
CREATE TABLE wrap.toasted (id bigint, payload text);
ALTER TABLE wrap.toasted ALTER COLUMN payload SET STORAGE EXTERNAL;
-- holds the load at row 1000 while the control session has the lock
CREATE FUNCTION wrap.hold(id bigint, payload text) RETURNS wrap.toasted LANGUAGE plpgsql VOLATILE AS $$
BEGIN
    IF id = 1000 THEN PERFORM pg_advisory_xact_lock_shared(250025); END IF;
    RETURN ROW(id, payload)::wrap.toasted;
END $$;
COPY (SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 2000) i)
    TO '/bench-data/oid-wrap.csv' WITH (FORMAT csv);
SQL
runuser -u postgres -- seekzstdsep convert --frame-size 1048576 /bench-data/oid-wrap.csv > /dev/null 2>&1 ||
    harness "seekzstdsep convert failed"

mkfifo /tmp/oid-wrap-control
psql -U postgres -X -q -At -d postgres < /tmp/oid-wrap-control > /dev/null 2>&1 &
control=$!
exec 3> /tmp/oid-wrap-control
echo "SELECT pg_advisory_lock(250025);" >&3
for ((i = 0; i < 100; ++i)); do
    [[ $(q "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted") == 1 ]] && break
    sleep 0.1
done
((i < 100)) || harness "the control session did not get the lock"
start=$(q "SELECT $nextoid")
PGAPPNAME=oid-wrap-load psql -U postgres -X -At -v ON_ERROR_STOP=1 -v VERBOSITY=verbose -d postgres -c \
    "SELECT count FROM wrap.load(ARRAY['INPUT=/bench-data/oid-wrap.csv.seek.zst', 'OUTPUT=wrap.toasted',
     'TYPE=CSV', 'PARALLEL_WORKERS=$workers', 'FILTER=wrap.hold(bigint,text)'])" > /tmp/oid-wrap-load.out 2>&1 &
load=$!
for ((i = 0; i < 600; ++i)); do
    [[ $(q "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") == 1 ]] && break
    kill -0 "$load" 2> /dev/null || harness "the load ended before the FILTER held it: $(cat /tmp/oid-wrap-load.out)"
    sleep 0.1
done
((i < 600)) || harness "the FILTER did not hold the load"
held=$(q "SELECT $nextoid")
stamp "load held: the counter was $start at its start and is $held now (the load took up to $((held - start - 1)) values)"
q "SELECT backend_type || ': ' || coalesce(wait_event_type || ':' || wait_event, 'running') FROM pg_stat_activity
   WHERE application_name = 'oid-wrap-load' OR backend_type LIKE '%bulkload%' ORDER BY 1" | sort | uniq -c
stamp "$(memory)"

stamp "advance to 2^32 - 1: $((4294967295 - held)) calls"
advance $((4294967295 - held)) "$sessions"
last=$(q "SELECT $nextoid")
((last < start)) || harness "the counter did not wrap short of the load's start: $last"
stamp "counter $last, $((start - last)) short of the load's start $start; $(memory)"

t0=$(date +%s.%N)
echo "SELECT pg_advisory_unlock(250025);" >&3
exec 3>&-
wait "$control"
wait "$load"
status=$?
stamp "load ended $(awk -v t0="$t0" -v t1="$(date +%s.%N)" 'BEGIN { printf "%.1f", t1 - t0 }')s after the unlock, psql exit $status:"
cat /tmp/oid-wrap-load.out
if ((status != 0)); then
    if grep -qE '^ERROR: +23505:' /tmp/oid-wrap-load.out && grep -q 'Key (chunk_id, chunk_seq)=' /tmp/oid-wrap-load.out; then
        echo "RED: the load failed with 23505 on the TOAST index: its new values share a chunk_id"
        exit 1
    fi
    harness "the load failed otherwise"
fi
toast=$(q "SELECT reltoastrelid::regclass FROM pg_class WHERE oid = 'wrap.toasted'::regclass")
toastidx=$(q "SELECT indexrelid::regclass FROM pg_index WHERE indrelid = '$toast'::regclass")
rows=$(q "SELECT count(*) FROM wrap.toasted")
values=$(q "SELECT count(DISTINCT chunk_id) FROM $toast")
shared=$(q "SELECT count(*) FROM (SELECT chunk_id, chunk_seq FROM $toast GROUP BY 1, 2 HAVING count(*) > 1) d")
same=$(q "SELECT count(*) FROM wrap.toasted WHERE payload = repeat(md5(id::text), 300)")
check=$(q "SELECT bt_index_check('$toastidx'::regclass, true)" 2>&1) || check="bt_index_check: $check"
echo "rows=$rows distinct chunk_ids=$values shared (chunk_id, chunk_seq)=$shared values read back=$same ${check:+$check}"
if ((rows == 2000 && values == 2000 && shared == 0 && same == 2000)) && [[ -z $check ]]; then
    echo "GREEN: the load committed; its 2,000 values have distinct chunk_ids and read back"
    exit 0
fi
echo "RED: the load committed but its values share chunk_ids or do not read back"
exit 1
