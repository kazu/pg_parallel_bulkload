use std/assert
use ./input-path-run.nu case-matrix

def main [] {
    let matrix = (case-matrix {sizes: '32', workers: '8 1 2 4', affinity: null, old_image: old, new_image: new})
    assert equal ($matrix | length) 32
    assert equal ($matrix | first 2 | get path) ['32/old-8/verify' '32/new-8/verify']
    assert equal ($matrix | where repeat == 2 | first 2 | get variant) [new old]
    assert equal ($matrix | where verify | length) 8
    assert equal ($matrix | where repeat != verify | length) 24
    assert equal ($matrix | where variant == old | get affinity | uniq) [false]
    assert equal ($matrix | where variant == new | get affinity | uniq) [true]
    let override = (case-matrix {sizes: '32', workers: '1', affinity: 'false', old_image: old, new_image: new})
    assert equal ($override | get affinity | uniq) [false]
    let whitespace = (case-matrix {sizes: "32\t64", workers: "1\t2", affinity: null, old_image: old, new_image: new})
    assert equal ($whitespace | length) 32
    let root = ($"tmp/input-path-test-(random uuid)" | path expand)
    mkdir $root
    "sizes=32\nworkers=1 2\n" | save -f ($root | path join config.txt)
    'rows=4 bytes=32 seed=20261016' | save -f ($root | path join input-32.txt)
    for workers in [1 2] {
        for variant in [old new] {
            for pass in [verify 1 2 3] {
                let dir = ($root | path join results 32 $"($variant)-($workers)" ($pass | into string))
                mkdir $dir
                '0' | save -f ($dir | path join exit)
                let digest = (if $pass == verify { '1234567890abcdef' } else { '0000000000000000' })
                [
                    {stage: catalog, seconds: 0.01, cpu_seconds: 0.01, cpu_percent: 100, records: 4, fields: 16, bytes: 32, frames: 2, digest: $digest}
                    {stage: input_to_fields, seconds: 0.02, cpu_seconds: 0.03, cpu_percent: 150, records: 4, fields: 16, bytes: 32, frames: 2, digest: $digest}
                    {stage: total, seconds: 0.03, cpu_seconds: 0.04, cpu_percent: 133.333, records: 4, fields: 16, bytes: 32, frames: 2, digest: $digest}
                ] | to csv | save -f ($dir | path join stages.csv)
            }
        }
    }
    let valid = (^nu bench/input-path-summary.nu $root | complete)
    assert equal $valid.exit_code 0 $valid.stderr
    assert equal (open ($root | path join input-path-summary.csv) | length) 12
    "sizes=32 64\nworkers=1 2\n" | save -f ($root | path join config.txt)
    let partial = (^nu bench/input-path-summary.nu $root --verify-only --size 32 | complete)
    assert equal $partial.exit_code 0 $partial.stderr
    assert not equal (^nu bench/input-path-summary.nu $root --verify-only --size 128 | complete).exit_code 0
    "sizes=32\nworkers=1 2\n" | save -f ($root | path join config.txt)
    let dir = ($root | path join results 32 new-2 verify)
    let file = ($dir | path join stages.csv)
    let original = (open --raw $file)
    $original | str replace --all '1234567890abcdef' 'abcdef1234567890' | save -f $file
    assert not equal (^nu bench/input-path-summary.nu $root --verify-only | complete).exit_code 0
    $original | save -f $file
    '3' | save -f ($dir | path join exit)
    assert not equal (^nu bench/input-path-summary.nu $root | complete).exit_code 0
    '0' | save -f ($dir | path join exit)
    $original | from csv | where stage != catalog | to csv | save -f $file
    assert not equal (^nu bench/input-path-summary.nu $root | complete).exit_code 0
    $original | from csv | update cpu_seconds 0.0 | update seconds 0.01 | to csv | save -f $file
    assert not equal (^nu bench/input-path-summary.nu $root | complete).exit_code 0
    for worker in [1 2] {
        for variant in [old new] {
            for repeat in [1 2 3] {
                let startup_count = (if $worker == 1 { 1 } else { $worker + 1 })
                let setup = (['db | PPBL_INPUT_PART,100,100,preparation,1,10000000,5000000,1,10000001'] | append (1..$startup_count | each {|i|
                    $"db | PPBL_INPUT_PART,(100 + $i),(100 + $i),worker_start,1,3000000,1500000,10000001,13000001"
                }))
                let processing = (1..$worker | each {|i|
                    let input_id = (if $variant == new { 300 + $i } else { 200 + $i })
                    let wall = (10000000 / $worker | into int)
                    let cpu = (5000000 / $worker | into int)
                    [$"db | PPBL_INPUT_PART,($input_id),($input_id),frame_input,1,($wall),($cpu),13000001,(13000001 + $wall)" $"db | PPBL_INPUT_PART,(200 + $i),(200 + $i),fields_receive,1,($wall),($cpu),23000001,(23000001 + $wall)"]
                } | flatten)
                $setup | append $processing | str join (char nl) | save -f ($root | path join $"db-32-($variant)-($worker)-($repeat).log")
            }
        }
    }
    let parts = (^nu bench/input-path-parts.nu $root | complete)
    assert equal $parts.exit_code 0 $parts.stderr
    let totals = (open ($root | path join input-path-part-summary.csv) | where stage == parts_sum)
    assert equal ($totals | length) 4
    assert equal ($totals.seconds_median | each { into float }) [0.033 0.039 0.033 0.039]
    let input = open ($root | path join input-path-part-summary.csv) | where stage == frame_input
    assert equal ($input.cpu_percent_median | each { into float }) [50.0 100.0 50.0 100.0]
    assert equal ($input.elapsed_seconds_median | each { into float }) [0.01 0.005 0.01 0.005]
    assert equal ($totals.cpu_percent_median | each { into float }) [50.0 69.64285714285714 50.0 69.64285714285714]
    "combined=true\n" | save --append ($root | path join config.txt)
    for log in (glob ($root | path join "db-*.log")) {
        let text = (open --raw $log | lines | where {|line| $line !~ ",fields_receive," } | str join (char nl))
        $text | save -f $log
    }
    let combined = (^nu bench/input-path-parts.nu $root | complete)
    assert equal $combined.exit_code 0 $combined.stderr
    let totals = (open ($root | path join input-path-part-summary.csv) | where stage == parts_sum)
    assert equal ($totals.seconds_median | each { into float }) [0.023 0.029 0.023 0.029]
    assert equal (open ($root | path join input-path-part-summary.csv) | where stage == fields_receive | length) 0
    let missing = ($root | path join db-32-new-2-3.log)
    let incomplete = (open --raw $missing | lines | where $it !~ '302,302' | str join (char nl))
    $incomplete | save -f $missing
    assert not equal (^nu bench/input-path-parts.nu $root | complete).exit_code 0
    rm -r $root
    print 'matched input path: full matrix, output mismatch, failed case, missing/overlapping stage checks passed'
}
