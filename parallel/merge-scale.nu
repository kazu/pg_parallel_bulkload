#!/usr/bin/env nu
# One CPU budget, the indexes table, three repeats, baseline and each MERGE_WORKERS value.
const root = path self ..

def checked [args: list<string>] {
    let result = (^docker ...$args | complete)
    if $result.exit_code != 0 {
        error make { msg: $"docker ($args | str join ' ') exited ($result.exit_code): ($result.stderr)" }
    }
    $result.stdout
}

def load_case [compose: list<string>, suite: string, workers: int, stage: int, repeat: int, role: string, merge_workers: int] {
    let baseline = $role == 'baseline'
    let loader = (if $baseline { 'pg_bulkload' } else { '/parity/loader.sh' })
    let suffix = (if $baseline { $env.BENCH_BASELINE_INPUT? | default '.data' } else { $env.BENCH_CANDIDATE_INPUT? | default '.seek.zst' })
    let case_name = (if $baseline { 'baseline' } else { $"candidate-m($merge_workers)" })
    let options = (if $baseline { '' } else { $"MERGE_WORKERS=($merge_workers) ($env.BENCH_LOADER_OPTS? | default '')" | str trim })
    checked ($compose | append ['exec' '-T' '-u' 'postgres' 'db' '/parity/ppbl-prepare.sh' $role]) | ignore
    let environment = [
        '-e' 'PARITY_LOADER' '-e' 'PPBL_LIBRARY_PREPARED=1'
        '-e' $"PARITY_WORKERS=($workers)" '-e' $"PARITY_LOADER_OPTS=($options)"
        '-e' $"BENCH_LOADER=($loader)" '-e' $"BENCH_SUITE=($suite)/($case_name)"
        '-e' $"BENCH_INPUT_SUFFIX=($suffix)"
        '-e' $"BENCH_TRUNCATE=($env.BENCH_TRUNCATE? | default '0')"
    ]
    let args = ($compose | append ['exec' '-T' '-u' 'postgres'] | append $environment | append [
        'db' 'timeout' '--kill-after=2s' $"($env.BENCH_TIMEOUT? | default '600')s"
        'nu' '/bench/case.nu' ($env.BENCH_KIND? | default 'indexes') 'direct'
        ($stage | into string) ($repeat | into string)
    ])
    checked $args | ignore
}

def main [cpus: int, workers: int, stage: int, ...merge_workers: int] {
    ulimit -v 4194304
    cd $root
    let suite = ($env.BENCH_SUITE? | default $"t5-merge-(date now | date to-timezone UTC | format date '%Y%m%dT%H%M%SZ')")
    let destination = $"tmp/t4-results/bench/($suite)"
    mkdir $destination
    let compose = ['compose' '-p' ($env.PARITY_PROJECT? | default 'ppbl-t4') '-f' ($env.PARITY_COMPOSE? | default 'docker/parallel/compose.yaml')]
    let settings = $"cpus=($cpus) workers=($workers) stage=($stage) merge_workers=($merge_workers | str join ' ') input_bytes=($env.BENCH_INPUT_BYTES? | default '16777216') kind=($env.BENCH_KIND? | default 'indexes') baseline_input=($env.BENCH_BASELINE_INPUT? | default '.data') candidate_input=($env.BENCH_CANDIDATE_INPUT? | default '.seek.zst') truncate=($env.BENCH_TRUNCATE? | default '0')\n"
    $settings | save --raw --force $"($destination)/settings.txt"

    with-env {PROFILE: '0', WAL_LEVEL: 'minimal', BENCH_CPUS: ($cpus | into string), PARITY_LOADER: '/parity/ppbl-loader.sh', BENCH_SUITE: $suite} {
        let outcome = (try {
            checked ($compose | append ['up' '-d' '--wait' '--force-recreate' 'db']) | ignore
            checked ($compose | append ['exec' '-T' 'db' 'chown' 'postgres:postgres' '/bench-data']) | ignore
            checked ($compose | append ['exec' '-T' '-u' 'postgres' '-e' $"INPUT_BYTES=($env.BENCH_INPUT_BYTES? | default '16777216')" 'db' 'nu' '/bench/prepare.nu']) | ignore
            checked ($compose | append ['exec' '-T' '-u' 'postgres' '-e' 'BENCH_SUITE' 'db' 'nu' '-c' 'let root = $"/bench-data/results/($env.BENCH_SUITE)"; mkdir $root; open --raw /sys/fs/cgroup/cpu.max | save --raw --force $"($root)/cpu.txt"']) | ignore
            for repeat in 1..3 {
                if ($env.BENCH_BASELINE? | default '1') != '0' {
                    load_case $compose $suite $workers $stage $repeat baseline 0
                }
                for m in $merge_workers {
                    load_case $compose $suite $workers $stage $repeat candidate $m
                }
            }
            { ok: true, message: '' }
        } catch {|e| { ok: false, message: $e.msg } })

        let logs = (^docker ...$compose logs --no-color db | complete)
        ($logs.stdout + $logs.stderr) | save --raw --append $"($destination)/db.log"
        let stopped = (^docker ...$compose stop -t 3 db | complete)
        let container = (^docker ...$compose ps -aq db | complete)
        let copied = (if $container.exit_code == 0 and ($container.stdout | str trim) != '' {
            ^docker cp $"($container.stdout | str trim):/bench-data/results/($suite)/." $destination | complete
        } else { { exit_code: 1, stderr: 'container not found' } })
        if not $outcome.ok { error make { msg: $outcome.message } }
        if $stopped.exit_code != 0 { error make { msg: $stopped.stderr } }
        if $copied.exit_code != 0 { error make { msg: $copied.stderr } }
    }
}
