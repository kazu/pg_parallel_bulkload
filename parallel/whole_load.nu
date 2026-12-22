#!/usr/bin/env nu

def main [] {
    let project = ($env.PPBL_GATE_PROJECT? | default 'ppbl-t4')
    let compose_file = ($env.PPBL_GATE_COMPOSE? | default 'docker/parallel/compose.yaml')
    let override = ($env.PPBL_GATE_OVERRIDE? | default '')
    let extra = if $override == '' {[]} else {['-f' $override]}
    let compose = (['docker' 'compose' '-p' $project '-f' $compose_file] ++ $extra)
    let destination = 'tmp/t4-results/bench'
    mkdir $destination
    let started = (date now)
    let argv = ($compose ++ [
        'exec' '-T' '-u' 'postgres' 'db' 'timeout' '900s' 'psql' '-X' '-v'
        'ON_ERROR_STOP=1' '-d' 'postgres' '-f' '/opt/ppbl/loader/bench/whole_load.sql'
    ])
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $"($result.stdout)($result.stderr)" | save -f ($destination | path join 'whole_load.log')
    let elapsed = (((date now) - $started) / 1sec)
    if $result.exit_code != 0 { exit $result.exit_code }
    let copy_sql = 'COPY (SELECT side, tbl, workers, rep, seconds, rows FROM whole.result ORDER BY tbl, side, workers, rep) TO STDOUT WITH CSV HEADER'
    let copy_argv = ($compose ++ [
        'exec' '-T' '-u' 'postgres' 'db' 'psql' '-X' '-q' '-v' 'ON_ERROR_STOP=1'
        '-d' 'postgres' '-c' $copy_sql
    ])
    let copy = (run-external ($copy_argv | first) ...($copy_argv | skip 1) | complete)
    if $copy.exit_code != 0 { error make {msg: $copy.stderr} }
    let rows = ($copy.stdout | from csv)
    if ($rows | length) != 30 { error make {msg: 'whole_load produced an unexpected number of trials'} }
    $rows | to csv | save -f ($destination | path join 'whole_load.csv')
    {case: 'whole_load', exit: $result.exit_code, elapsed_seconds: $elapsed,
        trials: ($rows | length), log: ($destination | path join 'whole_load.log'),
        records: ($destination | path join 'whole_load.csv')}
}
