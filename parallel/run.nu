#!/usr/bin/env nu

def capture [argv: list<string>, log: string] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $"($result.stdout)($result.stderr)" | save -f $log
    $result
}

def main [] {
    let destination = 'tmp/t4-results/bench'
    mkdir $destination
    let project = ($env.PPBL_GATE_PROJECT? | default 'ppbl-t4')
    let compose_file = ($env.PPBL_GATE_COMPOSE? | default 'docker/parallel/compose.yaml')
    let override = ($env.PPBL_GATE_OVERRIDE? | default '')
    let extra = if $override == '' {[]} else {['-f' $override]}
    let compose = (['docker' 'compose' '-p' $project '-f' $compose_file] ++ $extra)
    $env.PPBL_GATE_KEEP_RUNNING = '1'
    let gate = (capture ['bash' 'parallel/run.sh'] ($destination | path join 'gate.log'))
    mut status = $gate.exit_code
    if $status == 0 and ($env.RUN_BENCH? | default '1') == '1' {
        let bench = (capture ['nu' 'parallel/whole_load.nu'] ($destination | path join 'whole_load.status'))
        $status = $bench.exit_code
    }
    let stop = (capture ($compose ++ ['stop' '-t' '5' 'db']) ($destination | path join 'stop.log'))
    if $status == 0 and $stop.exit_code != 0 { $status = $stop.exit_code }
    if $status != 0 { exit $status }
}
