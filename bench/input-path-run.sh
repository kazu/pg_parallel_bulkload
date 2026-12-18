#!/usr/bin/env bash
set -euo pipefail
ulimit -v 4194304
cd "$(dirname "$0")/.."
root=${BENCH_ROOT:-tmp/input-path-$(date +%Y%m%d-%H%M%S)}
suite=$(basename "$root")
for container in ppbl-task008-existing-db-1 ppbl-task008-seekzstd-db-1 ppbl-task008-input-path-db-1; do
    if [[ $(docker inspect -f '{{.State.Running}}' "$container" 2>/dev/null) == true ]]; then
        echo "Another benchmark is running: $container" >&2; exit 2
    fi
done
[[ ! -e $root ]] || { echo "BENCH_ROOT must be new: $root" >&2; exit 2; }
mkdir -p "$root"
printf 'sizes=%s\nworkers=%s\n' "${BENCH_SIZES:-268435456}" "${BENCH_WORKERS:-8 1 2 4}" > "$root/config.txt"
printf 'old_style=%s\nold_image=%s\nnew_image=%s\n' "${BENCH_OLD_STYLE:-old}" "${BENCH_OLD_IMAGE:-ppbl-input-path-old:0}" "${BENCH_NEW_IMAGE:-ppbl-input-path-new:0}" >> "$root/config.txt"
printf 'new_style=%s\n' "${BENCH_NEW_STYLE:-old}" >> "$root/config.txt"
printf 'combined=%s\n' "${BENCH_COMBINED:-false}" >> "$root/config.txt"
export PROFILE=0 WAL_LEVEL=minimal BENCH_MEM_LIMIT=38g
export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-input-path-new:0} BENCH_CPUS=1
compose=(docker compose -p ppbl-task008-input-path -f docker/parallel/compose.yaml -f docker/bench/seekzstd-compose.yaml)
finish() {
    status=$?
    trap - EXIT
    "${compose[@]}" logs --no-color db > "$root/last-db.log" 2>&1 || true
    "${compose[@]}" stop -t 5 db || true
    printf '%s\n' "$status" > "$root/exit"
    exit "$status"
}
trap finish EXIT
cp bench/input-path*.rs bench/input-path*.sh bench/input-path*.nu bench/input-path.sql bench/seekzstd-prepare.sh bench/generate.c "$root/"
docker image inspect "${BENCH_OLD_IMAGE:-ppbl-input-path-old:0}" "${BENCH_NEW_IMAGE:-ppbl-input-path-new:0}" > "$root/images.json"
cp "${BENCH_OLD_SOURCE:-tmp/input-path-old}/input-path-source.sha256" "$root/old-source.sha256"
cp "${BENCH_NEW_SOURCE:-tmp/input-path-new}/input-path-source.sha256" "$root/new-source.sha256"
start_db() {
    "${compose[@]}" up -d --wait --force-recreate --no-build db
    "${compose[@]}" exec -T db chown postgres:postgres /bench-data
}
for bytes in ${BENCH_SIZES:-268435456}; do
    export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-input-path-new:0} BENCH_CPUS=1
    start_db
    "${compose[@]}" exec -T -u postgres -e INPUT_BYTES="$bytes" db bash /bench/seekzstd-prepare.sh
    "${compose[@]}" exec -T -u postgres db bash -c \
        'sha256sum /bench-data/csv-input.{data,seek.zst}; cat /bench-data/csv-input.meta; postgres --version' > "$root/input-$bytes.txt"
    # Verification is separate and its times are never used as benchmark results.
    for repeat in verify 1 2 3; do
        for workers in ${BENCH_WORKERS:-8 1 2 4}; do
            variants=(old new)
            [[ $repeat != 2 ]] || variants=(new old)
            for variant in "${variants[@]}"; do
                if [[ $variant == old ]]; then
                    export TASK008_BENCH_IMAGE=${BENCH_OLD_IMAGE:-ppbl-input-path-old:0}
                else
                    export TASK008_BENCH_IMAGE=${BENCH_NEW_IMAGE:-ppbl-input-path-new:0}
                fi
                export BENCH_CPUS=$workers
                affinity=false; [[ $variant != new ]] || affinity=true
                [[ -z ${BENCH_AFFINITY:-} ]] || affinity=$BENCH_AFFINITY
                verify=false; [[ $repeat != verify ]] || verify=true
                path="$bytes/$variant-$workers/$repeat"
                printf '%s BEGIN %s\n' "$(date -Iseconds)" "$path" | tee -a "$root/events.log"
                start_db
                printf 'affinity=%s\nverify=%s\n' "$affinity" "$verify" > "$root/options-${bytes}-${variant}-${workers}-${repeat}.txt"
                "${compose[@]}" exec -T -u postgres db bash -c \
                    'cat /sys/fs/cgroup/{cpu.max,memory.max,memory.swap.max}; sha256sum /usr/lib/postgresql/*/lib/ppbl.so' > "$root/resource-${bytes}-${variant}-${workers}-${repeat}.txt"
                "${compose[@]}" exec -T -u postgres db timeout --kill-after=2s 120s \
                    bash /bench/input-path-case.sh "$workers" "$affinity" "$verify" "/bench-data/results/$suite/$path"
                container=$("${compose[@]}" ps -q db)
                mkdir -p "$root/results/$path"
                docker cp "$container:/bench-data/results/$suite/$path/." "$root/results/$path/"
                "${compose[@]}" logs --no-color db > "$root/db-${bytes}-${variant}-${workers}-${repeat}.log"
                printf '%s END %s\n' "$(date -Iseconds)" "$path" | tee -a "$root/events.log"
            done
        done
        if [[ $repeat == verify ]]; then
            nu bench/input-path-summary.nu "$root" --verify-only --size "$bytes"
        fi
    done
done
nu bench/input-path-summary.nu "$root"
nu bench/input-path-parts.nu "$root"
