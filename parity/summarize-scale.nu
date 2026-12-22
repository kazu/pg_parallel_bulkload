#!/usr/bin/env nu

const result_columns = [wal kind loader stage repeat status load_seconds source_rows input_bytes wal_bytes relation_bytes vacuum_seconds]

def read-result [path: string, cores: int, role: string] {
    let fields = (open --raw $path | str trim | split row ',')
    if ($fields | length) != 12 { error make {msg: $"invalid result: ($path)"} }
    let row = ($result_columns | enumerate | reduce -f {cores: $cores role: $role} {|column, result|
        $result | upsert $column.item ($fields | get $column.index)
    })
    $row
}

def main [--data-root: string = '/bench-data'] {
    let suite = ($env.BENCH_SUITE? | default '')
    if $suite == '' { error make {msg: 'BENCH_SUITE is required'} }
    let destination = $"($data_root)/results/($suite)"
    let candidate = ($env.PARITY_LOADER? | default '')
    let flag = ($env.PARITY_WORKERS_FLAG? | default 'unset (upstream DIRECT: 1 worker at every CPU budget)')
    let settings = ([$"candidate=($candidate)" $"workers_flag=($flag)" 'baseline_workers=1 (upstream DIRECT)'] | str join (char nl))
    $"($settings)\n" | save -f $"($destination)/loader-settings.txt"
    let cases = ([1 2 4 8 16] | each {|cores|
        [baseline candidate] | each {|role|
            glob $"($destination)/($cores)-($role)/*/result.csv" | sort | each {|path| read-result $path $cores $role}
        } | flatten
    } | flatten)
    if ($cases | is-empty) { error make {msg: 'no scale results'} }
    $cases | to csv | save -f $"($destination)/results.csv"
    if ($cases | any {|row| $row.status != 'ok'}) { error make {msg: 'scale results contain failed cases'} }
    let summaries = ($cases
        | group-by {|row| $"($row.cores),($row.kind)"}
        | transpose key rows
        | each {|group|
            let baselines = ($group.rows | where role == baseline)
            let candidates = ($group.rows | where role == candidate)
            if ($baselines | length) != 3 or ($candidates | length) != 3 {
                error make {msg: $"missing scale trials for ($group.key)"}
            }
            let baseline = ($baselines | get load_seconds | each {into float} | math avg)
            let candidate = ($candidates | get load_seconds | each {into float} | math avg)
            {
                cores: ($baselines | first | get cores)
                kind: ($baselines | first | get kind)
                baseline_n: ($baselines | length)
                candidate_n: ($candidates | length)
                baseline_seconds: $baseline
                candidate_seconds: $candidate
                speedup: ($baseline / $candidate)
                no_regression: (if $candidate <= $baseline {'PASS'} else {'FAIL'})
            }
        } | sort-by cores kind)
    $summaries | to csv | save -f $"($destination)/summary.csv"
}
