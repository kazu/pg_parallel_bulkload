# Summarize existing bench/case.sh server logs; never manufacture missing stages.
def main [root: path] {
    let logs = (glob ($root | path join 'db-*.log'))
    let rows = ($logs | each {|file|
        let case = ($file | path basename | str replace '.log' '')
        let records = (open --raw $file | lines | parse --regex 'PPBL_INPUT_PROFILE,(?<pid>\d+),(?<tid>\d+),(?<stage>[a-z0-9_]+),(?<calls>\d+),(?<wall>\d+),(?<cpu>\d+),(?<first>\d+),(?<last>\d+)')
        if ($case =~ '-(old|new)-') and ($records | is-empty) {
            error make {msg: $"missing input profile in ($file)"}
        }
        if $case =~ '-(old|new)-' {
            let spec = ($case | parse 'db-{bytes}-{variant}-{workers}-{repeat}' | first)
            let result = ($root | path join results $spec.bytes $"($spec.variant)-($spec.workers)" $"repeat-($spec.repeat)" $"minimal-indexes-direct-0-($spec.repeat)" result.csv)
            if not ($result | path exists) { error make {msg: $"missing completed case result: ($result)"} }
            let status = (open --raw $result | str trim | split row ',' | get 5)
            if $status != ok { error make {msg: $"case failed: ($result)"} }
            let expected = (open --raw $file | lines | parse --regex 'PPBL_INPUT_PROFILE_EXPECT,(?<workers>\d+),(?<frames>\d+)')
            if ($expected | length) != 1 { error make {msg: $"missing/duplicate input dimensions in ($file)"} }
            let new = ($case =~ '-new-')
            let required = (if $new {
                [initialization open frame0_count reader_reuse frame_records_write producer_slot_wait producer_publish consumer_input_wait consumer_release]
            } else {
                [initialization open frame0_count frame_read_decode compressed_read decode]
            })
            for stage in $required {
                if $stage not-in $records.stage { error make {msg: $"missing ($stage) in ($file)"} }
            }
            let stage = (if $new { 'frame_records_write' } else { 'frame_read_decode' })
            let frames = ($expected.frames.0 | into int)
            let workers = ($expected.workers.0 | into int)
            if $workers != ($spec.workers | into int) { error make {msg: $"worker count differs from case: ($file)"} }
            let leader = ($records | where stage == initialization | first)
            let input = ($records | where stage == $stage | where {|r|
                $new or $workers == 1 or $r.pid != $leader.pid or $r.tid != $leader.tid
            })
            let calls = ($input.calls | each { into int } | math sum)
            if ($calls < $frames) or ($new and $calls != $frames) {
                error make {msg: $"incomplete frame counts in ($file): ($calls) calls, ($frames) frames"}
            }
            if ($input | select pid tid | uniq | length) < ([$workers $frames] | math min) {
                error make {msg: $"missing input worker/thread in ($file)"}
            }
        }
        $records | each {|r|
            {
                case: $case
                pid: ($r.pid | into int)
                tid: ($r.tid | into int)
                stage: $r.stage
                calls: ($r.calls | into int)
                wall_seconds: (($r.wall | into int) / 1e9)
                cpu_seconds: (($r.cpu | into int) / 1e9)
                first_ns: ($r.first | into int)
                last_ns: ($r.last | into int)
            }
        }
    } | flatten)
    if ($rows | is-empty) { error make {msg: 'no input profile records; use instrumented images'} }
    $rows | to csv | save -f ($root | path join input-profile-threads.csv)
    let summary = ($rows | group-by case stage | transpose case stages | each {|c|
        $c.stages | transpose stage runs | each {|s|
            let wall = ($s.runs.wall_seconds | math sum)
            let cpu = ($s.runs.cpu_seconds | math sum)
            let window = (($s.runs.last_ns | math max) - ($s.runs.first_ns | math min)) / 1e9
            {
                case: $c.case
                stage: $s.stage
                threads: ($s.runs | length)
                calls: ($s.runs.calls | math sum)
                summed_wall_seconds: $wall
                cpu_seconds: $cpu
                active_thread_cpu_percent: (if $wall > 0 { 100 * $cpu / $wall } else { 0 })
                window_seconds: $window
                window_cpu_cores: (if $window > 0 { $cpu / $window } else { 0 })
            }
        }
    } | flatten | sort-by case stage)
    $summary | to csv | save -f ($root | path join input-profile-summary.csv)
    print $"wrote ($rows | length) thread/stage rows and ($summary | length) stage totals"
}
