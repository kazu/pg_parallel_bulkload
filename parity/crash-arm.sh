#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
stage=$1
destination=$2
mkdir -p "$destination"
export PGAPPNAME=ppbl_parity_fault
runuser -u postgres -- bash /parity/loader.sh -d postgres "$destination/load.ctl" \
    -l "$destination/load.log" -P "$destination/parse.bad" -u "$destination/duplicate.bad" \
    > "$destination/load.stdout" 2> "$destination/load.stderr" &
loader_pid=$!
# The process sleeping in the pausing FILTER writes the heap: pg_bulkload's
# backend, or a ppbl load worker when the FILTER is PARALLEL SAFE.  The index
# build and the commit happen in the client backend of the load either way.
sleeper=
for ((attempt=0; attempt<200; ++attempt)); do
    sleeper=$(psql -U postgres -XAt -d postgres -c "SELECT pid FROM pg_stat_activity WHERE wait_event='PgSleep' AND (application_name='ppbl_parity_fault' OR backend_type='pg_parallel_bulkload worker') AND pid <> pg_backend_pid() LIMIT 1")
    [[ -z $sleeper ]] || break
    sleep 0.02
done
[[ -n $sleeper ]]
backend=$(psql -U postgres -XAt -d postgres -c "SELECT pid FROM pg_stat_activity WHERE application_name='ppbl_parity_fault' AND backend_type='client backend' AND pid <> pg_backend_pid() LIMIT 1")
[[ -n $backend ]]
case "$stage" in
    heap) backend=$sleeper; breakpoint=${PARITY_HEAP_BREAK:-writer_direct.c:629} ;;
    index) breakpoint=${PARITY_INDEX_BREAK:-_bt_buildadd} ;;
    precommit) breakpoint='RecordTransactionCommit' ;;
    postcommit) breakpoint='ProcArrayEndTransaction' ;;
    *) exit 2 ;;
esac
printf '%s\n' "$backend" > "$destination/backend.pid"
ignore=0
[[ $stage != index ]] || ignore=${PARITY_INDEX_IGNORE:-100}
# ppbl's leader and workers wake each other with latches (SIGUSR1): gdb must
# not stop there, or the process is stopped at the wrong point
printf 'set pagination off\nset breakpoint pending on\nhandle SIGUSR1 nostop noprint pass\nattach %s\nbreak %s\nignore 1 %s\nshell touch /parity-data/fault.go\ncontinue\nbt\nshell kill -STOP %s\ndetach\n' \
    "$backend" "$breakpoint" "$ignore" "$backend" > "$destination/stop.gdb"
gdb -q -batch -x "$destination/stop.gdb" > "$destination/gdb.log" 2>&1
if ! grep -q '^Breakpoint [0-9].*,\|^Thread .* hit Breakpoint' "$destination/gdb.log"; then
    exit 1
fi
if grep -q 'Error in testing breakpoint condition:\|Error in sourced command file:' "$destination/gdb.log"; then exit 1; fi
ps -o pid,stat,rss,vsz,args -p "$backend" > "$destination/stopped-process.txt"
awk 'NR==2 {if ($2 !~ /^T/) exit 1; found=1} END {if (!found) exit 1}' "$destination/stopped-process.txt"
touch "$destination/reached"
set +e
wait "$loader_pid"
status=$?
set -e
printf '%s\n' "$status" > "$destination/load.exit"
