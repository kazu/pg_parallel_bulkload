#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
root=${BENCH_ROOT:-tmp/seekzstd-bench-$(date +%Y%m%d-%H%M%S)}
suite=$(basename "$root")
compose=(docker compose -p ppbl-task008-seekzstd -f docker/parallel/compose.yaml -f docker/bench/seekzstd-compose.yaml)
export PROFILE=0 WAL_LEVEL=minimal BENCH_MEM_LIMIT=${BENCH_MEM_LIMIT:-38g}
export PARITY_LOADER=/parity/ppbl-loader.sh
export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-seekzstdsep-candidate:0} BENCH_CPUS=1
if [[ $(docker inspect -f '{{.State.Running}}' ppbl-task008-existing-db-1 2>/dev/null) == true ]]; then
    echo 'The existing whole benchmark is running; do not overlap measurements.' >&2
    exit 2
fi
if [[ -e $root ]]; then
    echo "BENCH_ROOT must be new: $root" >&2
    exit 2
fi
mkdir -p "$root/results"
cp bench/seekzstd.sh bench/seekzstd-prepare.sh bench/case.sh bench/schema.sql bench/generate.c "$root/"
docker image inspect "$TASK008_BENCH_IMAGE" "${BENCH_OLD_IMAGE:-ppbl-seekzstdsep-whole-before:0}" > "$root/images.json"
if [[ ${BENCH_INPUT_PROFILE:-0} == 1 ]]; then
    cp bench/input-profile.rs bench/input-profile*.nu "$root/"
    cp tmp/input-profile-old/input-profile-source.sha256 "$root/old-profile-source.sha256"
    cp tmp/input-profile-new/input-profile-source.sha256 "$root/new-profile-source.sha256"
fi
finish() {
    status=$?
    trap - EXIT
    "${compose[@]}" logs --no-color db > "$root/last-db.log" 2>&1 || true
    "${compose[@]}" stop -t 5 db || true
    printf '%s\n' "$status" > "$root/exit"
    exit "$status"
}
trap finish EXIT
start_db() {
    "${compose[@]}" up -d --wait --force-recreate --no-build db
    "${compose[@]}" exec -T db chown postgres:postgres /bench-data
}
for bytes in ${BENCH_SIZES:-268435456 1073741824 4294967296}; do
    export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-seekzstdsep-candidate:0} BENCH_CPUS=1
    start_db
    # indexes uses csv-input, exactly as bench/prepare.sh. Other table fixtures
    # are not part of this comparison and need not be generated.
    "${compose[@]}" exec -T -u postgres -e INPUT_BYTES="$bytes" db bash /bench/seekzstd-prepare.sh
    "${compose[@]}" exec -T -u postgres db bash -c \
        'sha256sum /bench-data/csv-input.{data,seek.zst}; cat /bench-data/csv-input.meta; postgres --version; cat /sys/fs/cgroup/{cpu.max,memory.max,memory.swap.max}; sha256sum /usr/lib/postgresql/*/lib/ppbl.so' \
        > "$root/input-$bytes.txt"
    for repeat in ${BENCH_REPEATS:-1 2 3}; do
        # kazu: reuse pg_bulkload measurements; one plain and one FIFO per size.
        specs=()
        # BENCH_PGB=0: the candidates only, pg_bulkload measured by an earlier
        # run; BENCH_PGB=pipe: pg_bulkload by FIFO alone
        case ${BENCH_PGB:-1} in
            0) ;;
            pipe) specs=('pipe 1') ;;
            *) specs=('plain 1' 'pipe 1') ;;
        esac
        for cores in ${BENCH_WORKERS:-8 1 2 4 16}; do
            specs+=("old $cores" "new $cores")
        done
        for spec in "${specs[@]}"; do
            read -r variant cpus <<< "$spec"
            if [[ $repeat != 1 && ( $variant == plain || $variant == pipe ) ]]; then
                continue
            fi
            # Reverse each old/new pair on the middle repetition.
            if [[ $repeat == 2 ]]; then
                case $variant in old) variant=new;; new) variant=old;; esac
            fi
            export BENCH_CPUS=$cpus
            role=candidate executable=/parity/loader.sh suffix=.seek.zst
            export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-seekzstdsep-candidate:0}
            # BENCH_OLD_LOADER_OPTS: the old side's own (an image without an option)
            loader_opts=${BENCH_LOADER_OPTS:-}
            case $variant in
                old) TASK008_BENCH_IMAGE=${BENCH_OLD_IMAGE:-ppbl-seekzstdsep-whole-before:0}
                     loader_opts=${BENCH_OLD_LOADER_OPTS-$loader_opts};;
                plain) role=baseline; executable=pg_bulkload; suffix=.data;;
                pipe) role=baseline; executable=pg_bulkload;;
            esac
            path="$bytes/$variant-$cpus/repeat-$repeat"
            printf '%s BEGIN %s\n' "$(date -Iseconds)" "$path" | tee -a "$root/events.log"
            start_db
            "${compose[@]}" exec -T -u postgres db /parity/ppbl-prepare.sh "$role"
            "${compose[@]}" exec -T -u postgres db bash -c \
                'cat /sys/fs/cgroup/{cpu.max,memory.max,memory.swap.max}; sha256sum /usr/lib/postgresql/*/lib/ppbl.so' \
                > "$root/resource-${bytes}-${variant}-${cpus}-${repeat}.txt"
            "${compose[@]}" exec -T -u postgres \
                -e PARITY_LOADER -e PPBL_LIBRARY_PREPARED=1 \
                -e PARITY_WORKERS="$cpus" -e PARITY_LOADER_OPTS="MERGE_WORKERS=$cpus EXTENT_BLOCKS=128${loader_opts:+ $loader_opts}" \
                -e BENCH_LOADER="$executable" -e BENCH_SUITE="$suite/$path" \
                -e BENCH_INPUT_SUFFIX="$suffix" \
                db timeout --kill-after=2s 1800s bash /bench/case.sh indexes direct 0 "$repeat"
            # Outside the timed load, compare the same row digest on all four
            # implementations. Regression probes separately cover index scans.
            "${compose[@]}" exec -T -u postgres db psql -X -At -v ON_ERROR_STOP=1 -d postgres \
                -c "SELECT count(*), min(seq), max(seq), sum(seq::numeric), sum(hashtextextended(ROW(seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540)::text,0)::numeric) FROM bench.packed" \
                > "$root/check-${bytes}-${variant}-${cpus}-${repeat}.txt"
            "${compose[@]}" logs --no-color db > "$root/db-${bytes}-${variant}-${cpus}-${repeat}.log"
            container=$("${compose[@]}" ps -q db)
            mkdir -p "$root/results/$path"
            docker cp "$container:/bench-data/results/$suite/$path/." "$root/results/$path/"
            printf '%s END %s\n' "$(date -Iseconds)" "$path" | tee -a "$root/events.log"
        done
    done
done
if [[ ${BENCH_INPUT_PROFILE:-0} == 1 ]]; then
    nu bench/input-profile-summary.nu "$root"
fi
