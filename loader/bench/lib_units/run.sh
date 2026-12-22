#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304

case_name=${1:?case name is required}
variant=${2:?lib or rust is required}
destination=${3:-/unit-bench-results}
[[ $case_name =~ ^[a-z][a-z_0-9]*$ ]]
[[ $variant == lib || $variant == rust ]]
case_dir="/unit-bench/lib_units/$case_name"
[[ -f $case_dir/setup.sql && -f $case_dir/run.sql && -f $case_dir/check.sql ]]
mkdir -p "$destination"
result="$destination/$case_name-$variant.csv"
conditions="$destination/$case_name-$variant-conditions.csv"
footprint_file="$destination/$case_name-$variant-footprint.csv"
setup_sha=$(sha256sum "$case_dir/setup.sql" | cut -d ' ' -f1)
run_sha=$(sha256sum "$case_dir/run.sql" | cut -d ' ' -f1)
check_sha=$(sha256sum "$case_dir/check.sql" | cut -d ' ' -f1)
if [[ $case_name == writer_large ]]; then
    writer_dir="$case_dir/../writer"
    setup_sha=$(sha256sum "$case_dir/setup.sql" "$writer_dir/large_setup.sql" \
        "$writer_dir/setup.sql" | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
    run_sha=$(sha256sum "$case_dir/run.sql" "$writer_dir/large_run.sql" | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
    check_sha=$(sha256sum "$case_dir/check.sql" "$writer_dir/large_check.sql" \
        "$writer_dir/check.sql" | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
fi
if [[ $case_name == writer_direct ]]; then
    writer_dir="$case_dir/../writer"
    setup_sha=$(sha256sum "$case_dir/setup.sql" "$writer_dir/setup.sql" \
        | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
    check_sha=$(sha256sum "$case_dir/check.sql" "$writer_dir/check.sql" \
        | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
fi
if [[ $case_name == writer_direct_empty ]]; then
    writer_dir="$case_dir/../writer"
    setup_sha=$(sha256sum "$case_dir/setup.sql" "$writer_dir/empty_setup.sql" \
        | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
fi
if [[ $case_name == special_mp ]]; then
    special_dir="$case_dir/../special"
    setup_sha=$(sha256sum "$case_dir/setup.sql" "$special_dir/setup.sql" \
        | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
    run_sha=$(sha256sum "$case_dir/run.sql" "$special_dir/multi_process.sql" \
        "$special_dir/binary_multi_process.sql" "$special_dir/binary_multi_process_one_row.sql" \
        | cut -d ' ' -f1 | sha256sum | cut -d ' ' -f1)
fi
run_prefix=()
if [[ $case_name == special_mp ]]; then
    run_prefix=(timeout --signal=TERM --kill-after=5s 25s env 'PGOPTIONS=-c statement_timeout=15s')
fi
cpu_method=${BENCH_CPU_METHOD:-unknown}
if [[ $case_name == special || $case_name == special_mp ]]; then
    cpu_method=backend_rusage
fi
if [[ -n ${BENCH_REP:-} ]]; then
    [[ $BENCH_REP =~ ^[123]$ ]]
    repetitions=("$BENCH_REP")
else
    repetitions=(1 2 3)
fi
if [[ ${BENCH_APPEND:-0} == 1 ]]; then
    [[ -f $result && -f $conditions ]]
    if [[ $case_name == special || $case_name == writer_direct ]]; then
        [[ -f $footprint_file ]]
    fi
else
    if [[ $case_name == writer* || $case_name == queue ]]; then
        printf 'fixture,stage,variant,rep,seconds,cpu_seconds,status,output_hex,backend_cpu_seconds\n' > "$result"
    else
        printf 'fixture,stage,variant,rep,seconds,cpu_seconds,status,output_hex\n' > "$result"
    fi
    printf 'case_name,variant,rep,product_version,source_sha256,probe_sha256,setup_sha256,run_sha256,check_sha256,pg_server_version,pgrx_version,cpu_method,image_id\n' > "$conditions"
    if [[ $case_name == special ]]; then
        printf 'fixture,variant,rep,heap_bytes,index_bytes,toast_bytes,lsf_bytes\n' \
            > "$footprint_file"
    elif [[ $case_name == writer_direct ]]; then
        printf 'fixture,variant,rep,object_kind,object_name,oid,present,bytes\n' \
            > "$footprint_file"
    fi
fi
if [[ $case_name == special || $case_name == writer_direct ]]; then
    footprint_hash=$(sha256sum "$case_dir/footprint.sql" | cut -d ' ' -f1)
    footprint_hash_file="$destination/$case_name-$variant-footprint.sha256"
    if [[ ${BENCH_APPEND:-0} == 1 && -f $footprint_hash_file ]]; then
        [[ $(cat "$footprint_hash_file") == "$footprint_hash" ]]
    fi
    printf '%s\n' "$footprint_hash" > "$footprint_hash_file"
fi
for rep in "${repetitions[@]}"; do
    pg_server_version=$(psql -X -q -t -A -U postgres -d postgres -c 'SHOW server_version' | tr -d '\r\n')
    psql -X -U postgres -v ON_ERROR_STOP=1 -v variant="$variant" -v rep="$rep" -d postgres \
        -f "$case_dir/setup.sql" > "$destination/$case_name-$variant-$rep-setup.log" 2>&1 || {
            status=$?
            cat "$destination/$case_name-$variant-$rep-setup.log" >&2
            exit "$status"
        }
    "${run_prefix[@]}" psql -X -q -t -A -U postgres -v ON_ERROR_STOP=1 -v variant="$variant" -v rep="$rep" -d postgres \
        -f "$case_dir/run.sql" >> "$result" 2> "$destination/$case_name-$variant-$rep-run.err" || {
            status=$?
            cat "$destination/$case_name-$variant-$rep-run.err" >&2
            exit "$status"
        }
    if [[ $case_name == logger ]]; then
        awk -f "$case_dir/check_stderr.awk" "$destination/$case_name-$variant-$rep-run.err" \
            > "$destination/$case_name-$variant-$rep-stderr-check.log"
    fi
    psql -X -U postgres -v ON_ERROR_STOP=1 -v variant="$variant" -v rep="$rep" -d postgres \
        -f "$case_dir/check.sql" > "$destination/$case_name-$variant-$rep-check.log" 2>&1 || {
            status=$?
            cat "$destination/$case_name-$variant-$rep-check.log" >&2
            exit "$status"
        }
    if [[ $case_name == special || $case_name == writer_direct ]]; then
        psql -X -q -t -A -U postgres -v ON_ERROR_STOP=1 -v variant="$variant" -v rep="$rep" -d postgres \
            -f "$case_dir/footprint.sql" >> "$footprint_file" \
            2> "$destination/$case_name-$variant-$rep-footprint.err"
    fi
    printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' \
        "$case_name" "$variant" "$rep" \
        "${BENCH_PRODUCT_VERSION:-unknown}" "${BENCH_SOURCE_SHA256:-unknown}" \
        "${BENCH_PROBE_SHA256:-unknown}" "$setup_sha" "$run_sha" "$check_sha" \
        "$pg_server_version" "${BENCH_PGRX_VERSION:-unknown}" \
        "$cpu_method" "${BENCH_IMAGE_ID:-unknown}" >> "$conditions"
done
printf '%s\n' "$result"
