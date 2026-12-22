#!/usr/bin/env nu

const result_columns = [wal kind loader stage repeat status load_seconds source_rows input_bytes wal_bytes relation_bytes vacuum_seconds]

def read-result [path: string] {
    let fields = (open --raw $path | str trim | split row ',')
    if ($fields | length) != 12 { error make {msg: $"invalid result: ($path)"} }
    $result_columns | enumerate | reduce -f {} {|column, row|
        $row | upsert $column.item ($fields | get $column.index)
    }
}

def main [suite: string, --data-root: string = '/bench-data'] {
    let destination = $"($data_root)/results/($suite)"
    let paths = (glob $"($destination)/**/result.csv" | sort)
    let results = ($paths | each {|path| read-result $path})
    if ($results | is-empty) { error make {msg: $"no result.csv in ($destination)"} }
    $results | to csv | save -f $"($destination)/results.csv"
    let summary = ($results
        | where status == ok
        | group-by {|row| [$row.wal $row.kind $row.loader $row.stage] | str join ','}
        | transpose key rows
        | each {|group|
            let first = ($group.rows | first)
            let seconds = ($group.rows | get load_seconds | each {into float})
            let rows = ($group.rows | get source_rows | each {into float} | math sum)
            let bytes = ($group.rows | get input_bytes | each {into float} | math sum)
            let total = ($seconds | math sum)
            {
                wal: $first.wal
                kind: $first.kind
                loader: $first.loader
                stage: $first.stage
                n: ($group.rows | length)
                mean_seconds: ($seconds | math avg)
                min_seconds: ($seconds | math min)
                max_seconds: ($seconds | math max)
                rows_per_second: ($rows / $total)
                MB_per_second: ($bytes / $total / 1000000)
                target_10x_seconds: (($seconds | math avg) / 10)
            }
        } | sort-by wal kind loader stage)
    $summary | to csv | save -f $"($destination)/summary.csv"
}
