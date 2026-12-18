#!/usr/bin/env bash
# pg_bulkload's own stage timers (its USE_PROFILE=1 build, image ppbl-t1:1) for
# the T1 bench tables at the CPU budgets of bench/scale.sh: the same schema,
# input and eviction as bench/case.sh, the load called through psql so that
# the INFO lines of BULKLOAD_PROFILE_PRINT come back.  One CSV row per load:
# cores,kind,repeat,INIT,READER,WRITER,RESET,FLUSH,MERGE,INDEX,REINDEX,FINI,
# with the seconds of pg_bulkload's GLOBAL profile.
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
export PROFILE=1 WAL_LEVEL=minimal
compose=(docker compose -p "${PARITY_PROJECT:-ppbl-t1-profile}" -f docker/bench/compose.yaml -f docker/parity/scale-compose.yaml)
destination=${PARITY_RESULTS:-tmp/t4-results}/bench/pgb-stages-$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$destination"
printf 'cores,kind,repeat,INIT,READER,WRITER,RESET,FLUSH,MERGE,INDEX,REINDEX,FINI\n' > "$destination/stages.csv"
# PGB_STAGES_CORES / PGB_STAGES_KINDS narrow the matrix; BENCH_INPUT_BYTES sizes the input (16 MiB)
for cores in ${PGB_STAGES_CORES:-1 2 4 8 16}; do
    export BENCH_CPUS=$cores
    "${compose[@]}" up -d --wait --force-recreate db > /dev/null
    "${compose[@]}" exec -T db chown postgres:postgres /bench-data
    "${compose[@]}" exec -T -u postgres -e INPUT_BYTES="${BENCH_INPUT_BYTES:-16777216}" db bash /bench/prepare.sh > /dev/null
    for repeat in 1 2 3; do
        for kind in ${PGB_STAGES_KINDS:-narrow toast indexes}; do
            input=/bench-data/csv-input.data
            [[ $kind != toast ]] || input=/bench-data/toast-input.data
            out=$destination/$cores-$kind-$repeat.log
            "${compose[@]}" exec -T -u postgres -e kind="$kind" -e input="$input" db bash -c '
                set -euo pipefail
                psql -X -q -v ON_ERROR_STOP=1 -d postgres -v kind="$kind" -f /bench/schema.sql > /dev/null
                psql -X -q -c CHECKPOINT
                /bench-data/generate evict "$input"
                psql -X -v ON_ERROR_STOP=1 -d postgres -c "SELECT * FROM pgbulkload.pg_bulkload(ARRAY['"'"'INPUT='"'"' || '"'"'"$input"'"'"', '"'"'OUTPUT=bench.sample'"'"', '"'"'WRITER=DIRECT'"'"', '"'"'TYPE=CSV'"'"'])"
            ' > "$out" 2>&1
            awk -v cores="$cores" -v kind="$kind" -v repeat="$repeat" '
                /^INFO:  <GLOBAL>/ { g = 1; next }
                /^INFO:  </ { g = 0 }
                g && /^INFO:  / { v[++n] = $3 }
                END { printf "%s,%s,%s", cores, kind, repeat; for (i = 1; i <= n; i++) printf ",%s", v[i]; printf "\n" }
            ' "$out" >> "$destination/stages.csv"
        done
    done
done
"${compose[@]}" stop -t 3 db > /dev/null
echo "$destination"
