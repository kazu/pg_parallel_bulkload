#!/usr/bin/env nu

def invoke [command: list<string>, --allow-failure] {
    let result = (do { run-external ($command | first) ...($command | skip 1) } | complete)
    if $result.stdout != '' { print -n $result.stdout }
    if $result.stderr != '' { print -e -n $result.stderr }
    if $result.exit_code != 0 and not $allow_failure { error make {msg: $"exit ($result.exit_code): ($command | str join ' ')"} }
    $result
}

def compose-args [] {
    mut args = [-p ($env.PARITY_PROJECT? | default 'ppbl-t2-scale') -f ($env.PARITY_COMPOSE? | default 'docker/bench/compose.yaml')]
    let overlay = ($env.PARITY_SCALE_COMPOSE? | default 'docker/parity/scale-compose.yaml')
    if $overlay != '' { $args = ($args | append [-f $overlay]) }
    $args
}

def compose [args: list<string>, --allow-failure] {
    let result = (invoke ([docker compose] | append (compose-args) | append $args) --allow-failure=$allow_failure)
    if $allow_failure { $result }
}

def case-table [kinds: list<string>] {
    mut cases = []
    for cores in [1 2 4 8 16] {
        for repeat in [1 2 3] {
            let roles = (if $repeat == 2 {[candidate baseline]} else {[baseline candidate]})
            for kind in $kinds {
                for role in $roles {
                    $cases = ($cases | append {cores: $cores repeat: $repeat kind: $kind role: $role})
                }
            }
        }
    }
    $cases
}

def worker [suite: string, destination: string] {
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    $env.PARITY_LOADER = ($env.PARITY_LOADER? | default '/usr/lib/postgresql/18/bin/pg_bulkload')
    compose [build db]
    compose [up -d --wait db]
    compose [exec -T db chown postgres:postgres /bench-data]
    compose [exec -T -u postgres -e $"INPUT_BYTES=($env.INPUT_BYTES? | default '268435456')" db nu /bench/prepare.nu]
    compose [exec -T -u postgres -e BENCH_SUITE db nu /bench/manifest.nu scale]
    let kinds = ($env.BENCH_KINDS? | default 'narrow toast indexes' | split row -r '\s+' | where $it != '')
    let cases = (case-table $kinds)
    for cores in [1 2 4 8 16] {
        $env.BENCH_CPUS = ($cores | into string)
        let logs = (compose [logs --no-color db] --allow-failure)
        $"($logs.stdout)($logs.stderr)" | save --append $"($destination)/db.log"
        compose [up -d --wait --force-recreate db]
        compose [exec -T -u postgres -e BENCH_SUITE -e BENCH_CPUS db nu -c 'mkdir $"/bench-data/results/($env.BENCH_SUITE)"; open --raw /sys/fs/cgroup/cpu.max | save -f $"/bench-data/results/($env.BENCH_SUITE)/cpu-($env.BENCH_CPUS).txt"']
        for case in ($cases | where cores == $cores) {
            let role = $case.role
            let executable = (if $role == baseline {'pg_bulkload'} else {'/parity/loader.nu'})
            let suffix = (if $role == baseline { $env.BENCH_BASELINE_INPUT? | default '.data' } else { $env.BENCH_CANDIDATE_INPUT? | default '.seek.zst' })
            let prepare = ($env.PARITY_PREPARE_LOADER? | default '')
            if $prepare != '' { compose [exec -T -u postgres db $prepare $role] }
            let prepared = (if $prepare == '' {''} else {'1'})
            compose [exec -T -u postgres -e PARITY_LOADER -e $"PPBL_LIBRARY_PREPARED=($prepared)" -e PARITY_WORKERS_FLAG -e $"PARITY_WORKERS=($cores)" -e PARITY_LOADER_OPTS -e $"BENCH_LOADER=($executable)" -e $"BENCH_SUITE=($suite)/($cores)-($role)" -e $"BENCH_INPUT_SUFFIX=($suffix)" db timeout --kill-after=2s '20s' nu /bench/case.nu $case.kind ($env.BENCH_WRITER? | default 'direct') '0' ($case.repeat | into string)]
        }
    }
    compose [exec -T -u postgres -e BENCH_SUITE -e PARITY_LOADER -e PARITY_WORKERS_FLAG db nu /parity/summarize-scale.nu]
}

def main [--worker] {
    cd ($env.FILE_PWD | path dirname)
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    $env.PARITY_LOADER = ($env.PARITY_LOADER? | default '/usr/lib/postgresql/18/bin/pg_bulkload')
    let suite = ($env.BENCH_SUITE? | default $"scale-(date now | date to-timezone UTC | format date '%Y%m%dT%H%M%SZ')")
    $env.BENCH_SUITE = $suite
    let destination = $"($env.PARITY_RESULTS? | default 'tmp/t2-results')/bench/($suite)"
    mkdir $destination
    if $worker { worker $suite $destination; return }
    let started = (date now)
    let result = (invoke [timeout --signal=TERM --kill-after=5s '570s' /usr/bin/time -v nu bench/scale.nu --worker] --allow-failure)
    $result.stdout | save -f $"($destination)/run.log"
    $result.stderr | save -f $"($destination)/run.err"
    let logs = (compose [logs --no-color db] --allow-failure)
    $"($logs.stdout)($logs.stderr)" | save --append $"($destination)/db.log"
    let stop = (compose [stop -t '3' db] --allow-failure)
    let container = (compose [ps -aq db] --allow-failure | get stdout | str trim)
    let copied = (if $container == '' {false} else {(invoke [docker cp $"($container):/bench-data/results/($suite)/." $"($destination)/"] --allow-failure | get exit_code) == 0})
    let elapsed = (((date now) - $started) / 1sec)
    let failed = ($result.exit_code != 0 or $stop.exit_code != 0 or not $copied or $elapsed >= 600)
    let final_status = (if $failed {1} else {0})
    $"exit=($final_status)\nelapsed_seconds=($elapsed)\nworker_status=($result.exit_code)\nstop_status=($stop.exit_code)\ncopy_status=(if $copied {0} else {1})\n" | save -f $"($destination)/run.status"
    if $failed { error make {msg: 'scale benchmark failed'} }
}
