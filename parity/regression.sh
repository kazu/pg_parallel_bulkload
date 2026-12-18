#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
export PGOPTIONS='-c statement_timeout=15000 -c lock_timeout=15000'
destination=${PARITY_REGRESSION_RESULTS:-/parity-data/regression}
mkdir -p "$destination/bin"
rm -rf "$destination/source"
cp -a /opt/pg_bulkload/bin "$destination/source"
ln -sf /usr/lib/postgresql/18/bin/psql "$destination/bin/psql"
cp /parity/loader.sh "$destination/bin/pg_bulkload"
chmod +x "$destination/bin/pg_bulkload"
cd "$destination/source"
set +e
PATH="$destination/bin:$PATH" /usr/bin/time -v make installcheck USE_PGXS=1 \
    REGRESS_OPTS="--dbname=contrib_regression --encoding=UTF8 --bindir=$destination/bin" > "$destination/run.log" 2>&1
status=$?
set -e
printf '%s\n' "$status" > "$destination/exit"
for artifact in results regression.diffs regression.out; do
    if [[ -e $artifact ]]; then cp -a "$artifact" "$destination/"; fi
done
grep -Fxq '1..10' "$destination/run.log"
shopt -s nullglob
failed=0
printf 'test,result\n' > "$destination/classified.csv"
for test in init load_bin load_csv load_remote load_function load_encoding load_check load_filter load_parallel write_bin; do
    result=UNKNOWN_DIFFERENCE
    for expected in "expected/$test.out" expected/"$test"_[0-9].out; do
        if cmp -s "$expected" "results/$test.out"; then result=PASS; break; fi
        if [[ $test == load_function ]]; then
            awk -f /parity/normalize-timing.awk "$expected" > "$destination/expected-timing.out"
            awk -f /parity/normalize-timing.awk "results/$test.out" > "$destination/actual-timing.out"
            if cmp -s "$destination/expected-timing.out" "$destination/actual-timing.out"; then
                result=KNOWN_TIMING_ASSERTION
                break
            fi
        fi
    done
    printf '%s,%s\n' "$test" "$result" >> "$destination/classified.csv"
    [[ $result != UNKNOWN_DIFFERENCE ]] || failed=$((failed+1))
done
if [[ $status != 0 ]]; then
    [[ $status == 2 && $failed == 0 ]] || exit 1
    grep -Fxq 'load_function,KNOWN_TIMING_ASSERTION' "$destination/classified.csv"
    grep -Fxq '# 1 of 10 tests failed.' "$destination/run.log"
fi
[[ $failed == 0 ]]
