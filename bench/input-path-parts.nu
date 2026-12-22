# Per-thread exclusive scopes; never interpret their sum as elapsed latency.
def main [root: path] {
    let config = (open --raw ($root | path join config.txt) | lines | parse '{key}={value}' | transpose -r -d)
    let combined = (($config.combined? | default 'false') == 'true')
    let stages = if $combined { [preparation worker_start frame_input] } else { [preparation worker_start frame_input fields_receive] }
    mut runs = []
    mut threads = []
    for bytes in ($config.sizes | split row --regex '\s+' | where $it != '') {
        for workers in ($config.workers | split row --regex '\s+' | where $it != '') {
            for variant in [old new] {
                for repeat in [1 2 3] {
                    let log = ($root | path join $"db-($bytes)-($variant)-($workers)-($repeat).log")
                    let rows = (open --raw $log | lines | parse --regex 'PPBL_INPUT_PART,(?<pid>[0-9]+),(?<tid>[0-9]+),(?<stage>[a-z_]+),(?<calls>[0-9]+),(?<wall>[0-9]+),(?<cpu>[0-9]+),(?<start>[0-9]+),(?<end>[0-9]+)' | update calls { into int } | update wall { into int } | update cpu { into int } | update start { into int } | update end { into int })
                    if ($rows | any {|r| $r.end <= $r.start or $r.wall > ($r.end - $r.start) }) { error make {msg: $"invalid interval timestamps: ($log)"} }
                    if ($rows.stage | uniq | sort) != ($stages | sort) { error make {msg: $"missing/unexpected parts: ($log)"} }
                    for stage in $stages {
                        let selected = ($rows | where stage == $stage)
                        let n = ($workers | into int)
                        let expected = (if $stage == preparation { 1 } else if $stage == worker_start { if $n == 1 { 1 } else { $n + 1 } } else { $n })
                        if ($selected | length) != $expected or ($selected | select pid tid | uniq | length) != $expected {
                            error make {msg: $"missing/duplicate thread metrics for ($stage): ($log)"}
                        }
                    }
                    let inputs = ($rows | where stage == frame_input | each {|r| $"($r.pid)/($r.tid)" } | sort)
                    let consumers = ($rows | where stage == fields_receive | each {|r| $"($r.pid)/($r.tid)" } | sort)
                    let style = if $variant == old { $config.old_style? | default old } else { $config.new_style? | default new }
                    if not $combined and (($style == old and $inputs != $consumers) or ($style == new and ($inputs | any {|id| $id in $consumers }))) {
                        error make {msg: $"unexpected producer/consumer identities: ($log)"}
                    }
                    let key = {bytes: $bytes, variant: $variant, workers: $workers, repeat: $repeat}
                    $threads = ($threads | append ($rows | each {|r| $key | merge $r }))
                    mut parts = []
                    for stage in $stages {
                        let selected = ($rows | where stage == $stage)
                        let wall = (($selected.wall | math sum) / 1e9)
                        let cpu = (($selected.cpu | math sum) / 1e9)
                        let start = $selected.start | math min
                        let end = $selected.end | math max
                        let elapsed = ($end - $start) / 1e9
                        $parts = ($parts | append ($key | merge {stage: $stage, seconds: $wall, elapsed_seconds: $elapsed, start_ns: $start, end_ns: $end, cpu_seconds: $cpu, cpu_percent: (100 * $cpu / $elapsed)}))
                    }
                    let wall = ($parts.seconds | math sum)
                    let cpu = ($parts.cpu_seconds | math sum)
                    let start = $parts.start_ns | math min
                    let end = $parts.end_ns | math max
                    let elapsed = ($end - $start) / 1e9
                    $runs = ($runs | append $parts | append ($key | merge {stage: parts_sum, seconds: $wall, elapsed_seconds: $elapsed, start_ns: $start, end_ns: $end, cpu_seconds: $cpu, cpu_percent: (100 * $cpu / $elapsed)}))
                }
            }
        }
    }
    $threads | to csv | save -f ($root | path join input-path-part-threads.csv)
    $runs | to csv | save -f ($root | path join input-path-part-runs.csv)
    $runs | group-by bytes variant workers stage --to-table | each {|g|
        $g | reject items | merge {n: ($g.items | length), seconds_median: ($g.items.seconds | math median), elapsed_seconds_median: ($g.items.elapsed_seconds | math median), cpu_seconds_median: ($g.items.cpu_seconds | math median), cpu_percent_median: ($g.items.cpu_percent | math median)}
    } | to csv | save -f ($root | path join input-path-part-summary.csv)
    print $"summarized ($runs | length) part rows from ($threads | length) thread rows"
}
