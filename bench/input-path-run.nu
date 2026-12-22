# Run the input-only comparison. Case records describe one invocation; the
# matrix is a table so ordering and provenance remain visible to the caller.
const repo = path self ..

def checked [args: list<string>] {
    let result = (run-external $args.0 ...($args | skip 1) | complete)
    if $result.exit_code != 0 {
        $"($result.exit_code)\n" | save -f $env.INPUT_PATH_RUN_EXIT
        error make {msg: $"command failed (($result.exit_code)): ($args | str join ' '): ($result.stderr)"}
    }
    $result.stdout
}

def compose [config: record, args: list<string>] {
    checked ($config.compose | append $args)
}

def start-db [config: record] {
    compose $config [up -d --wait --force-recreate --no-build db] | ignore
    compose $config [exec -T db chown postgres:postgres /bench-data] | ignore
}

export def case-matrix [config: record] {
    mut cases = []
    for bytes in ($config.sizes | split row --regex '\s+' | where $it != '') {
        for repeat in [verify 1 2 3] {
            for workers in ($config.workers | split row --regex '\s+' | where $it != '') {
                let variants = if $repeat == 2 { [new old] } else { [old new] }
                for variant in $variants {
                    let affinity = if $config.affinity == null { $variant == new } else { $config.affinity | into bool }
                    let verify = ($repeat == verify)
                    let image = if $variant == old { $config.old_image } else { $config.new_image }
                    let path = $"($bytes)/($variant)-($workers)/($repeat)"
                    $cases = ($cases | append {bytes: $bytes, variant: $variant, workers: $workers, repeat: $repeat, path: $path, affinity: $affinity, verify: $verify, image: $image})
                }
            }
        }
    }
    $cases
}

def save-event [root: path, label: string, path: string] {
    let at = (date now | format date '%Y-%m-%dT%H:%M:%S%:z')
    let line = $"($at) ($label) ($path)\n"
    $line | save --append ($root | path join events.log)
    print ($line | str trim --right)
}

def run-case [config: record, case: record, major: string] {
    let root = $config.root
    let tag = $"($case.bytes)-($case.variant)-($case.workers)-($case.repeat)"
    save-event $root BEGIN $case.path
    $env.TASK008_BENCH_IMAGE = $case.image
    $env.BENCH_CPUS = $case.workers
    start-db $config
    $"affinity=($case.affinity)\nverify=($case.verify)\n" | save -f ($root | path join $"options-($tag).txt")
    let limits = (compose $config [exec -T -u postgres db cat /sys/fs/cgroup/cpu.max /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.swap.max])
    let library = $"/usr/lib/postgresql/($major)/lib/ppbl.so"
    let checksum = (compose $config [exec -T -u postgres db sha256sum $library])
    $"($limits)($checksum)" | save -f ($root | path join $"resource-($tag).txt")
    let destination = $"/bench-data/results/($config.suite)/($case.path)"
    compose $config [exec -T -u postgres db timeout --kill-after=2s 120s nu /bench/input-path-case.nu $case.workers ($case.affinity | into string) ($case.verify | into string) $destination] | ignore
    let container = (compose $config [ps -q db] | str trim)
    let result = ($root | path join results $case.path)
    mkdir $result
    checked [docker cp $"($container):($destination)/." $result] | ignore
    compose $config [logs --no-color db] | save -f ($root | path join $"db-($tag).log")
    save-event $root END $case.path
}

def run-bench [config: record] {
    let root = $config.root
    let cases = (case-matrix $config)
    for bytes in ($config.sizes | split row --regex '\s+' | where $it != '') {
        $env.TASK008_BENCH_IMAGE = $config.new_image
        $env.BENCH_CPUS = '1'
        start-db $config
        compose $config [exec -T -u postgres -e $"INPUT_BYTES=($bytes)" db nu /bench/seekzstd-prepare.nu] | ignore
        let hashes = (compose $config [exec -T -u postgres db sha256sum /bench-data/csv-input.data /bench-data/csv-input.seek.zst])
        let meta = (compose $config [exec -T -u postgres db cat /bench-data/csv-input.meta])
        let version = (compose $config [exec -T -u postgres db postgres --version])
        $"($hashes)($meta)($version)" | save -f ($root | path join $"input-($bytes).txt")
        let major = ($version | parse --regex 'PostgreSQL\) (?<major>[0-9]+)' | get major.0)
        for case in ($cases | where bytes == $bytes) {
            run-case $config $case $major
            if $case.variant == new and $case.repeat == verify and $case.workers == ($config.workers | split row --regex '\s+' | where $it != '' | last) {
                checked [nu bench/input-path-summary.nu $root --verify-only --size $bytes] | ignore
            }
        }
    }
    checked [nu bench/input-path-summary.nu $root] | ignore
    checked [nu bench/input-path-parts.nu $root] | ignore
}

def main [] {
    cd $repo
    let root = ($env.BENCH_ROOT? | default $"tmp/input-path-(date now | format date '%Y%m%d-%H%M%S')" | path expand)
    let suite = ($root | path basename)
    let sizes = ($env.BENCH_SIZES? | default '268435456')
    let workers = ($env.BENCH_WORKERS? | default '8 1 2 4')
    let old_image = ($env.BENCH_OLD_IMAGE? | default 'ppbl-input-path-old:0')
    let new_image = ($env.BENCH_NEW_IMAGE? | default 'ppbl-input-path-new:0')
    let compose_args = [docker compose -p ppbl-task008-input-path -f docker/parallel/compose.yaml -f docker/bench/seekzstd-compose.yaml]
    let config = {root: $root, suite: $suite, sizes: $sizes, workers: $workers, affinity: ($env.BENCH_AFFINITY?), old_image: $old_image, new_image: $new_image, compose: $compose_args}
    for container in [ppbl-task008-existing-db-1 ppbl-task008-seekzstd-db-1 ppbl-task008-input-path-db-1] {
        let state = (run-external docker inspect '-f' '{{.State.Running}}' $container | complete)
        if $state.exit_code == 0 and ($state.stdout | str trim) == 'true' {
            error make {msg: $"Another benchmark is running: ($container)"}
        }
    }
    if ($root | path exists) { error make {msg: $"BENCH_ROOT must be new: ($root)"} }
    mkdir $root
    $env.INPUT_PATH_RUN_EXIT = ($root | path join exit)
    $"sizes=($sizes)\nworkers=($workers)\nold_style=($env.BENCH_OLD_STYLE? | default old)\nold_image=($old_image)\nnew_image=($new_image)\nnew_style=($env.BENCH_NEW_STYLE? | default old)\ncombined=($env.BENCH_COMBINED? | default false)\n" | save -f ($root | path join config.txt)
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    $env.BENCH_MEM_LIMIT = '38g'
    $env.TASK008_BENCH_IMAGE = $new_image
    $env.BENCH_CPUS = '1'
    for pattern in ['bench/input-path*.rs' 'bench/input-path*.nu'] {
        for file in (glob $pattern) { cp $file $root }
    }
    cp bench/input-path.sql bench/seekzstd-prepare.nu $root
    let outcome = (try {
        let old_source = ($env.BENCH_OLD_SOURCE? | default 'tmp/input-path-old')
        let new_source = ($env.BENCH_NEW_SOURCE? | default 'tmp/input-path-new')
        let new_generator = ($new_source | path join bench generate.c)
        cp $new_generator ($root | path join generate.c)
        checked [docker image inspect $old_image $new_image] | save -f ($root | path join images.json)
        cp ($old_source | path join input-path-source.sha256) ($root | path join old-source.sha256)
        cp ($new_source | path join input-path-source.sha256) ($root | path join new-source.sha256)
        run-bench $config
        {ok: true}
    } catch {|err| {ok: false, error: $err.msg} })
    let logs = (run-external ...($compose_args | append [logs --no-color db]) | complete)
    $"($logs.stdout)($logs.stderr)" | save -f ($root | path join last-db.log)
    run-external ...($compose_args | append [stop -t 5 db]) | complete | ignore
    let status = if $outcome.ok { 0 } else if ($env.INPUT_PATH_RUN_EXIT | path exists) { open --raw $env.INPUT_PATH_RUN_EXIT | str trim | into int } else { 1 }
    $"($status)\n" | save -f ($root | path join exit)
    if not $outcome.ok { print --stderr $outcome.error }
    exit $status
}
