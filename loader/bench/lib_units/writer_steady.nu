def read-runs [path: path, variant: string] {
    let rows = (open --raw $path | from csv --noheaders --no-infer |
        rename stage seconds cgroup_cpu_seconds backend_cpu_seconds)
    if ($rows | length) != 2000 {
        error make {msg: $"expected 2000 writer steady rows for ($variant)"}
    }
    let runs = ($rows | each {|row|
        let seconds = ($row.seconds | into float)
        let cgroup = ($row.cgroup_cpu_seconds | into float)
        let backend = ($row.backend_cpu_seconds | into float)
        if $row.stage not-in [writer_init writer_close] or
            $seconds <= 0 or $cgroup < 0 or $backend < 0 {
            error make {msg: $"invalid writer steady row for ($variant)"}
        }
        {variant: $variant, stage: $row.stage, seconds: $seconds,
         cgroup_cpu_seconds: $cgroup, backend_cpu_seconds: $backend}
    })
    for stage in [writer_init writer_close] {
        if ($runs | where stage == $stage | length) != 1000 {
            error make {msg: $"expected 1000 rows for ($variant)/($stage)"}
        }
    }
    $runs
}

def main [lib: path, rust: path, output: path] {
    let runs = ((read-runs $lib lib) | append (read-runs $rust rust))
    let summary = ([lib rust] | each {|variant|
        [writer_init writer_close] | each {|stage|
            let stage_runs = ($runs | where variant == $variant and stage == $stage)
            let sorted_seconds = ($stage_runs.seconds | sort)
            let first_quartile = ($stage_runs | first 250 | get seconds | math avg)
            let last_quartile = ($stage_runs | last 250 | get seconds | math avg)
            {variant: $variant, stage: $stage, calls: 1000,
             wall_total: ($stage_runs.seconds | math sum),
             cgroup_cpu_total: ($stage_runs.cgroup_cpu_seconds | math sum),
             backend_cpu_total: ($stage_runs.backend_cpu_seconds | math sum),
             wall_p50: ($sorted_seconds | math median),
             wall_p95: ($sorted_seconds | get 949),
             first_quartile_wall_mean: $first_quartile,
             last_quartile_wall_mean: $last_quartile,
             drift_ratio: ($last_quartile / $first_quartile)}
        }
    } | flatten)
    $summary | to csv | save -f $output
    let comparison = ([writer_init writer_close] | each {|stage|
        let old = ($summary | where stage == $stage and variant == lib | first)
        let new = ($summary | where stage == $stage and variant == rust | first)
        let quality = (if $old.drift_ratio < 0.9 or $old.drift_ratio > 1.1 or
            $new.drift_ratio < 0.9 or $new.drift_ratio > 1.1 {
            'drift'
        } else if $old.cgroup_cpu_total == 0 or $new.cgroup_cpu_total == 0 {
            'low_cpu_resolution'
        } else { 'stable_1000_calls' })
        {stage: $stage, quality: $quality,
         wall_speedup: ($old.wall_total / $new.wall_total),
         cgroup_cpu_speedup: (if $new.cgroup_cpu_total > 0 {
             $old.cgroup_cpu_total / $new.cgroup_cpu_total
         } else { null }),
         backend_cpu_speedup: (if $new.backend_cpu_total > 0 {
             $old.backend_cpu_total / $new.backend_cpu_total
         } else { null })}
    })
    let parsed = ($output | path parse)
    let comparison_path = ($parsed.parent | path join $"($parsed.stem)-speed.csv")
    $comparison | to csv | save -f $comparison_path
    print $comparison_path
}
