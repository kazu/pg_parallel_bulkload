#!/usr/bin/env nu
# Whole-loader comparison for seekzstdsep input; orchestration and records are Nu.
const compose = [compose -p ppbl-task008-seekzstd -f docker/parallel/compose.yaml -f docker/bench/seekzstd-compose.yaml]
const digest_sql = 'SELECT count(*), min(seq), max(seq), sum(seq::numeric), sum(hashtextextended(ROW(seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540)::text,0)::numeric) FROM bench.packed'
const repository = (path self | path dirname | path dirname)
const bench_files = [case.nu seekzstd-prepare.nu seekzstd-probe.nu schema.sql copy.sql generate.c]

def docker-result [args: list<string>] {
    do { ^docker ...$args } | complete
}

def docker-checked [args: list<string>, label: string] {
    let result = (docker-result $args)
    if $result.exit_code != 0 {
        error make {msg: $"($label) failed with exit status ($result.exit_code): ($result.stderr)"}
    }
    $result.stdout
}

def compose-checked [args: list<string>, label: string] {
    docker-checked ($compose ++ $args) $label
}

def image-id [image: string] {
    docker-checked [image inspect --format '{{.Id}}' $image] $"inspect ($image)" | str trim
}

def ensure-nu-runtime [] {
    let runtime = ($env.BENCH_NU_RUNTIME_IMAGE? | default 'ppbl-bench-nu-runtime:0.118.0')
    if (docker-result [image inspect $runtime]).exit_code != 0 {
        docker-checked [build --quiet --target bench_nu_download -f docker/parallel/Dockerfile -t $runtime .] 'build pinned Nu runtime' | ignore
    }
    {image: $runtime, id: (image-id $runtime)}
}

def ensure-nu-overlay [source: string, runtime: record] {
    let source_id = (image-id $source)
    let source_short = ($source_id | str replace 'sha256:' '' | str substring 0..11)
    let runtime_short = ($runtime.id | str replace 'sha256:' '' | str substring 0..11)
    let overlay = $"ppbl-bench-nu:($source_short)-($runtime_short)"
    if (docker-result [image inspect $overlay]).exit_code != 0 {
        docker-checked [
            build --quiet -f docker/bench/nu-overlay.Dockerfile
            --build-arg $"BASE_IMAGE=($source)"
            --build-arg $"NU_RUNTIME_IMAGE=($runtime.image)"
            -t $overlay .
        ] $"overlay Nu on ($source)" | ignore
    }
    let version = (docker-checked [run --rm --network none --read-only --entrypoint nu $overlay --version] $"Nu runtime in ($overlay)" | str trim)
    if $version != '0.118.0' { error make {msg: $"expected Nu 0.118.0 in ($overlay), got ($version)"} }
    let source_layers = (docker-checked [image inspect --format '{{json .RootFS.Layers}}' $source] 'source layers' | from json)
    let overlay_layers = (docker-checked [image inspect --format '{{json .RootFS.Layers}}' $overlay] 'overlay layers' | from json)
    if (($overlay_layers | length) != (($source_layers | length) + 1)
        or ($overlay_layers | first ($source_layers | length)) != $source_layers) {
        error make {msg: $"Nu overlay changed source filesystem layers: ($source)"}
    }
    {source: $source, source_id: $source_id, overlay: $overlay, overlay_id: (image-id $overlay)}
}

def numbers [name: string, fallback: string] {
    ($env | get -o $name | default $fallback | split row --regex '\s+' | where $it != '' | each { into int })
}

def specs [workers: list<int>, pgb: string] {
    let baselines = match $pgb {
        '0' => [],
        'pipe' => [{variant: pipe, cpus: 1}],
        _ => [{variant: plain, cpus: 1}, {variant: pipe, cpus: 1}],
    }
    $workers | reduce --fold $baselines {|cpus, acc|
        $acc ++ [{variant: old, cpus: $cpus}, {variant: new, cpus: $cpus}]
    }
}

def plan [sizes: list<int>, repeats: list<int>, workers: list<int>, pgb: string] {
    mut rows = []
    for bytes in $sizes {
        for repeat in $repeats {
            for spec in (specs $workers $pgb) {
                if $repeat != 1 and $spec.variant in [plain pipe] { continue }
                let variant = if $repeat == 2 {
                    match $spec.variant { old => 'new', new => 'old', _ => $spec.variant }
                } else { $spec.variant }
                $rows = ($rows | append {
                    bytes: $bytes,
                    repeat: $repeat,
                    variant: $variant,
                    cpus: $spec.cpus,
                    path: $"($bytes)/($variant)-($spec.cpus)/repeat-($repeat)",
                })
            }
        }
    }
    $rows
}

def case-details [case: record, new_image: string, old_image: string] {
    let variant = $case.variant
    let cpus = $case.cpus
    let role = if $variant in [plain pipe] { 'baseline' } else { 'candidate' }
    let loader_opts = if $variant == 'old' {
        $env.BENCH_OLD_LOADER_OPTS? | default ($env.BENCH_LOADER_OPTS? | default '')
    } else { $env.BENCH_LOADER_OPTS? | default '' }
    {
        image: (if $variant == 'old' { $old_image } else { $new_image }),
        role: $role,
        executable: (if $role == 'baseline' { 'pg_bulkload' } else { '/parity/loader.sh' }),
        suffix: (if $variant == 'plain' { '.data' } else { '.seek.zst' }),
        loader_opts: $loader_opts,
        parity_loader_opts: $"MERGE_WORKERS=($cpus) EXTENT_BLOCKS=128($loader_opts | if $in == '' { '' } else { $' ($in)' })",
    }
}

def load-argv [case: record, suite: string]: nothing -> list<string> {
    [
        exec -T -u postgres
        -e PARITY_LOADER -e PPBL_LIBRARY_PREPARED=1
        -e $"PARITY_WORKERS=($case.cpus)" -e $"PARITY_LOADER_OPTS=($case.parity_loader_opts)"
        -e $"BENCH_LOADER=($case.executable)" -e $"BENCH_SUITE=($suite)/($case.path)"
        -e $"BENCH_INPUT_SUFFIX=($case.suffix)"
        db timeout --kill-after=2s 1800s nu /bench/case.nu indexes direct '0' ($case.repeat | into string)
    ]
}

def start-db [] {
    compose-checked [up -d --wait --force-recreate --no-build db] 'start db' | ignore
    compose-checked [exec -T db chown postgres:postgres /bench-data] 'chown bench-data' | ignore
    compose-checked [exec -T db nu --version] 'Nu runtime in benchmark image' | ignore
    let container = (compose-checked [ps -q db] 'container id' | str trim)
    for file in $bench_files {
        docker-checked [cp $"bench/($file)" $"($container):/bench/($file)"] $"copy ($file) to db" | ignore
    }
}

def event [root: string, phase: string, path: string] {
    $"((date now | format date '%+')) ($phase) ($path)\n" | save --append ($root | path join events.log)
}

def save-text [value: string, destination: string] {
    $value | save -f $destination
}

def run-suite [root: string, suite: string] {
    let new_source = ($env.BENCH_NEW_IMAGE? | default 'ppbl-seekzstdsep-candidate:0')
    let old_source = ($env.BENCH_OLD_IMAGE? | default 'ppbl-seekzstdsep-whole-before:0')
    image-id $new_source | ignore
    image-id $old_source | ignore
    let runtime = (ensure-nu-runtime)
    let new = (ensure-nu-overlay $new_source $runtime)
    let old = (ensure-nu-overlay $old_source $runtime)
    let new_image = $new.overlay
    let old_image = $old.overlay
    let sizes = (numbers BENCH_SIZES '268435456 1073741824 4294967296')
    let repeats = (numbers BENCH_REPEATS '1 2 3')
    let workers = (numbers BENCH_WORKERS '8 1 2 4 16')
    let cases = (plan $sizes $repeats $workers ($env.BENCH_PGB? | default '1')
        | each {|case| $case | merge (case-details $case $new_image $old_image) })
    if ($cases | is-empty) { error make {msg: 'no seekzstd cases selected'} }
    $cases | to csv | save -f ($root | path join case-plan.csv)
    $"path,load_exit,logs_exit,copy_exit\n" | save -f ($root | path join case-status.csv)
    {
        profile: $env.PROFILE,
        wal_level: $env.WAL_LEVEL,
        memory_limit: $env.BENCH_MEM_LIMIT,
        input_profile: ($env.BENCH_INPUT_PROFILE? | default '0'),
        pgb: ($env.BENCH_PGB? | default '1'),
        repeats: $repeats,
        sizes: $sizes,
        workers: $workers,
        new_image: $new_image,
        old_image: $old_image,
        new_source: $new,
        old_source: $old,
        nu_runtime: $runtime,
    } | to nuon | save -f ($root | path join configuration.nuon)

    for file in ($bench_files | prepend seekzstd.nu) {
        cp ($'bench/($file)') $root
    }
    if ($env.BENCH_INPUT_PROFILE? | default '0') == '1' {
        cp bench/input-profile.rs $root
        for file in (glob 'bench/input-profile*.nu') { cp $file $root }
        cp tmp/input-profile-old/input-profile-source.sha256 ($root | path join old-profile-source.sha256)
        cp tmp/input-profile-new/input-profile-source.sha256 ($root | path join new-profile-source.sha256)
    }
    let images = (docker-checked [image inspect $new_source $old_source $new_image $old_image $runtime.image] 'image inspect')
    save-text $images ($root | path join images.json)

    $env.TASK008_BENCH_IMAGE = $new_image
    $env.BENCH_CPUS = '1'
    for bytes in $sizes {
        $env.TASK008_BENCH_IMAGE = $new_image
        $env.BENCH_CPUS = '1'
        start-db
        compose-checked ([exec -T -u postgres -e $"INPUT_BYTES=($bytes)" db nu /bench/seekzstd-prepare.nu]) 'prepare input' | ignore
        let input = (compose-checked [exec -T -u postgres db nu /bench/seekzstd-probe.nu input] 'input probe')
        save-text $input ($root | path join $"input-($bytes).txt")

        for case in ($cases | where bytes == $bytes) {
            let variant = $case.variant
            let cpus = $case.cpus
            let repeat = $case.repeat
            let path = $case.path
            event $root BEGIN $path
            $env.BENCH_CPUS = ($cpus | into string)
            $env.TASK008_BENCH_IMAGE = $case.image

            start-db
            compose-checked [exec -T -u postgres db /parity/ppbl-prepare.sh $case.role] 'prepare role' | ignore
            let resource = (compose-checked [exec -T -u postgres db nu /bench/seekzstd-probe.nu resource] 'resource probe')
            save-text $resource ($root | path join $"resource-($bytes)-($variant)-($cpus)-($repeat).txt")
            let load = (docker-result ($compose ++ (load-argv $case $suite)))
            let stem = $"case-($bytes)-($variant)-($cpus)-($repeat)"
            save-text $load.stdout ($root | path join $"($stem).stdout")
            save-text $load.stderr ($root | path join $"($stem).stderr")
            $"($load.exit_code)\n" | save -f ($root | path join $"($stem).exit")
            let logs = (docker-result ($compose ++ [logs --no-color db]))
            save-text ($logs.stdout + $logs.stderr) ($root | path join $"db-($bytes)-($variant)-($cpus)-($repeat).log")
            let container = (compose-checked [ps -q db] 'container id' | str trim)
            let destination = ($root | path join results $path)
            mkdir $destination
            let copied = (docker-result [cp $"($container):/bench-data/results/($suite)/($path)/." $destination])
            save-text ($copied.stdout + $copied.stderr) ($root | path join $"($stem).copy.log")
            [{path: $path, load_exit: $load.exit_code, logs_exit: $logs.exit_code, copy_exit: $copied.exit_code}]
                | to csv --noheaders | save --append ($root | path join case-status.csv)
            if $load.exit_code != 0 { error make {msg: $"load failed: ($path), exit ($load.exit_code)"} }
            if $logs.exit_code != 0 { error make {msg: $"db logs failed: ($logs.stderr)"} }
            if $copied.exit_code != 0 { error make {msg: $"copy result failed: ($copied.stderr)"} }

            let check = (compose-checked [exec -T -u postgres db psql -X -At -v ON_ERROR_STOP=1 -d postgres -c $digest_sql] 'row digest')
            save-text $check ($root | path join $"check-($bytes)-($variant)-($cpus)-($repeat).txt")
            event $root END $path
        }
    }
    if ($env.BENCH_INPUT_PROFILE? | default '0') == '1' {
        ^nu bench/input-profile-summary.nu $root
        if $env.LAST_EXIT_CODE != 0 { error make {msg: 'input profile summary failed'} }
    }
}

def main [] {
    cd $repository
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    $env.BENCH_MEM_LIMIT = ($env.BENCH_MEM_LIMIT? | default '38g')
    $env.PARITY_LOADER = '/parity/ppbl-loader.sh'
    let root = ($env.BENCH_ROOT? | default $"tmp/seekzstd-bench-((date now | format date '%Y%m%d-%H%M%S'))" | path expand)
    let suite = ($root | path basename)
    if ($root | path exists) { error make {msg: $"BENCH_ROOT must be new: ($root)"} }
    let existing = (docker-result [inspect -f '{{.State.Running}}' ppbl-task008-existing-db-1])
    if ($existing.stdout | str trim) == 'true' {
        error make {msg: 'The existing whole benchmark is running; do not overlap measurements.'}
    }
    mkdir ($root | path join results)
    let code = (try { run-suite $root $suite; 0 } catch {|err|
        print -e $err.msg
        1
    })
    let logs = (docker-result ($compose ++ [logs --no-color db]))
    save-text ($logs.stdout + $logs.stderr) ($root | path join last-db.log)
    let stop = (docker-result ($compose ++ [stop -t '5' db]))
    save-text ($stop.stdout + $stop.stderr) ($root | path join cleanup.log)
    $"($code)\n" | save -f ($root | path join exit)
    exit $code
}
