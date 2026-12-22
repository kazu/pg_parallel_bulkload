#!/usr/bin/env nu

def compose-args [] { [-p ppbl-t1-compact -f docker/bench/compose.yaml] }

def invoke [command: list<string>, --allow-failure] {
    let result = (do { run-external ($command | first) ...($command | skip 1) } | complete)
    if $result.stdout != '' { print -n $result.stdout }
    if $result.stderr != '' { print -e -n $result.stderr }
    if $result.exit_code != 0 and not $allow_failure { error make {msg: $"exit ($result.exit_code): ($command | str join ' ')"} }
    $result
}

def compose [args: list<string>, --allow-failure] {
    let result = (invoke ([docker compose] | append (compose-args) | append $args) --allow-failure=$allow_failure)
    if $allow_failure { $result }
}

def case-table [wal: string] {
    mut cases = []
    for repeat in [1 2 3] {
        if $wal == minimal {
            let loaders = (if $repeat == 2 {[copy_indexed direct]} else {[direct copy_indexed]})
            for kind in [narrow toast indexes duplicate_old duplicate_new check filter special collation fixed] {
                for loader in $loaders { $cases = ($cases | append {wal: $wal kind: $kind loader: $loader stage: 0 repeat: $repeat}) }
            }
            for loader in [parallel buffered copy_build] { $cases = ($cases | append {wal: $wal kind: narrow loader: $loader stage: 0 repeat: $repeat}) }
            for stage in [1 2] {
                for loader in [direct parallel buffered copy_indexed copy_build] { $cases = ($cases | append {wal: $wal kind: narrow loader: $loader stage: $stage repeat: $repeat}) }
            }
        } else {
            for loader in [direct parallel buffered copy_indexed copy_build] { $cases = ($cases | append {wal: $wal kind: narrow loader: $loader stage: 0 repeat: $repeat}) }
        }
    }
    $cases
}

def run-cases [cases: table, suite: string] {
    mut failures = 0
    for case in $cases {
        print $"case wal=($case.wal) kind=($case.kind) loader=($case.loader) stage=($case.stage) repeat=($case.repeat)"
        let result = (compose [exec -T -u postgres -e $"BENCH_SUITE=($suite)" db timeout --kill-after=2s '20s' nu /bench/case.nu $case.kind $case.loader ($case.stage | into string) ($case.repeat | into string)] --allow-failure)
        if $result.exit_code != 0 {
            $failures += 1
            compose [exec -T -u postgres db pg_isready -q]
        }
    }
    $failures
}

def worker [suite: string] {
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    compose [build db]
    compose [up -d --wait db]
    compose [exec -T db chown postgres:postgres /bench-data]
    compose [exec -T -u postgres -e $"INPUT_BYTES=($env.INPUT_BYTES? | default '268435456')" db nu /bench/prepare.nu]
    compose [exec -T -u postgres -e $"BENCH_SUITE=($suite)" db nu /bench/manifest.nu compact]
    mut failures = (run-cases (case-table minimal) $suite)
    $env.WAL_LEVEL = 'replica'
    compose [up -d --wait --force-recreate db]
    $failures += (run-cases (case-table replica) $suite)
    compose [exec -T -u postgres db nu /bench/summarize.nu $suite]
    $env.PROFILE = '1'
    $env.WAL_LEVEL = 'minimal'
    compose [build db]
    compose [up -d --wait --force-recreate db]
    compose [exec -T -u postgres -e INPUT_BYTES=8388608 db nu /bench/prepare.nu]
    for kind in [narrow toast indexes] {
        print $"profile kind=($kind) loader=direct input_bytes=8388608"
        let result = (compose [exec -T -e $"BENCH_SUITE=($suite)/profiles" db timeout --kill-after=2s '25s' nu /bench/profile.nu $kind direct '0' '1'] --allow-failure)
        if $result.exit_code != 0 { print $"profile unavailable: ($kind) (see saved logs)" }
    }
    print $"failed_cases=($failures)"
    if $failures != 0 { error make {msg: $"($failures) benchmark cases failed"} }
}

def main [--worker] {
    cd ($env.FILE_PWD | path dirname)
    $env.PROFILE = '0'
    $env.WAL_LEVEL = 'minimal'
    let suite = ($env.BENCH_SUITE? | default $"compact-(date now | date to-timezone UTC | format date '%Y%m%dT%H%M%SZ')")
    $env.BENCH_SUITE = $suite
    if $worker { worker $suite; return }
    let destination = $"tmp/t1-results/($suite)"
    mkdir $destination
    let started = (date now)
    let result = (invoke [timeout --signal=TERM --kill-after=5s '570s' nu bench/run.nu --worker] --allow-failure)
    let stop = (invoke ([timeout --kill-after=1s '9s' docker compose] | append (compose-args) | append [stop -t '3' db]) --allow-failure)
    let container = (compose [ps -a -q db] --allow-failure | get stdout | str trim)
    let copied = (if $container == '' {false} else {(invoke [timeout --kill-after=1s '8s' docker cp $"($container):/bench-data/results/($suite)/." $"($destination)/"] --allow-failure | get exit_code) == 0})
    let elapsed = (((date now) - $started) / 1sec)
    $"elapsed_seconds=($elapsed)\nworker_status=($result.exit_code)\nstop_status=($stop.exit_code)\ncopy_status=(if $copied {0} else {1})\n" | save -f $"($destination)/run.status"
    if $result.exit_code != 0 or $stop.exit_code != 0 or not $copied or $elapsed >= 600 { error make {msg: 'compact benchmark failed'} }
}
