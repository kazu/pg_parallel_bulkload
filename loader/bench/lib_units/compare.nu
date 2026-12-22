def main [input: path, --baseline-only, --reference: path, --conditions: path] {
    let rows = (open --raw $input | from csv --no-infer)
    if ($rows | is-empty) { error make {msg: 'no measurements'} }
    let required = [fixture stage variant rep seconds cpu_seconds status output_hex]
    if ($required | any {|name| $name not-in ($rows | columns)}) {
        error make {msg: 'missing measurement column'}
    }
    let has_backend_cpu = ('backend_cpu_seconds' in ($rows | columns))
    mut normalized = []
    for row in $rows {
        if $row.variant not-in [lib rust] { error make {msg: $"unknown variant: ($row.variant)"} }
        let seconds = ($row.seconds | into float)
        let cpu_seconds = ($row.cpu_seconds | into float)
        if $seconds <= 0 or $cpu_seconds < 0 { error make {msg: 'invalid elapsed or CPU time'} }
        let backend_cpu_seconds = (if $has_backend_cpu { $row.backend_cpu_seconds | into float } else { null })
        if $has_backend_cpu and $backend_cpu_seconds < 0 {
            error make {msg: 'invalid backend CPU time'}
        }
        if $row.status not-in [ok error] { error make {msg: $"unknown status: ($row.status)"} }
        let bad_hex = ($row.output_hex | str replace -ra '[0-9a-f]' '')
        if $bad_hex != '' or (($row.output_hex | str length) mod 2) != 0 {
            error make {msg: $"invalid output hex for ($row.fixture)/($row.stage)"}
        }
        $normalized = ($normalized | append ($row | merge {seconds: $seconds,
            cpu_seconds: $cpu_seconds, backend_cpu_seconds: $backend_cpu_seconds}))
    }
    let measurements = $normalized
    let keys = ($measurements | select fixture stage rep variant | uniq)
    if ($keys | length) != ($measurements | length) { error make {msg: 'duplicate measurement key'} }
    for run in ($measurements | group-by fixture stage variant | transpose fixture stages | each {|f|
        $f.stages | transpose stage variants | each {|s|
            $s.variants | transpose variant runs | each {|v|
                {fixture: $f.fixture, stage: $s.stage, variant: $v.variant,
                 reps: ($v.runs.rep | sort)}
            }
        } | flatten
    } | flatten) {
        if $run.reps != ['1' '2' '3'] {
            error make {msg: $"expected exactly reps 1,2,3 for ($run.fixture)/($run.stage)/($run.variant)"}
        }
    }
    if $reference != null {
        let reference_rows = (open --raw $reference | from csv --no-infer | where variant == lib)
        let expected = ($reference_rows | select fixture stage | uniq | sort-by fixture stage)
        let actual = ($measurements | where variant == lib |
            select fixture stage | uniq | sort-by fixture stage)
        if $actual != $expected {
            error make {msg: 'fixture/stage set differs from frozen reference'}
        }
        for item in $expected {
            let frozen = ($reference_rows | where fixture == $item.fixture and stage == $item.stage |
                select status output_hex | uniq)
            let current = ($measurements | where variant == lib and
                fixture == $item.fixture and stage == $item.stage |
                select status output_hex | uniq)
            if ($frozen | length) != 1 or $current != $frozen {
                error make {msg: $"lib result differs from frozen reference: ($item.fixture)/($item.stage)"}
            }
        }
    }
    let conditions_verified = ($conditions != null)
    if $conditions_verified {
        let condition_rows = (open --raw $conditions | from csv --no-infer)
        let fields = [case_name variant rep product_version source_sha256 probe_sha256
            setup_sha256 run_sha256 check_sha256 pg_server_version pgrx_version cpu_method image_id]
        if ($fields | any {|name| $name not-in ($condition_rows | columns)}) {
            error make {msg: 'missing condition column'}
        }
        if (($condition_rows | length) != 6) or (($condition_rows | select case_name variant rep | uniq | length) != 6) {
            error make {msg: 'need six distinct variant/repetition condition rows'}
        }
        if (($condition_rows.case_name | uniq | length) != 1) {
            error make {msg: 'conditions mix cases'}
        }
        for field in [setup_sha256 run_sha256 check_sha256 pg_server_version pgrx_version cpu_method] {
            if (($condition_rows | get $field | uniq | length) != 1) {
                error make {msg: $"condition changed between repetitions: ($field)"}
            }
        }
        for variant in [lib rust] {
            let variant_rows = ($condition_rows | where variant == $variant)
            for field in [product_version source_sha256 probe_sha256 image_id] {
                if (($variant_rows | get $field | uniq | length) != 1) {
                    error make {msg: $"variant condition changed between repetitions: ($variant)/($field)"}
                }
            }
        }
        for rep in ['1' '2' '3'] {
            let lib = ($condition_rows | where variant == lib and rep == $rep)
            let rust = ($condition_rows | where variant == rust and rep == $rep)
            if ($lib | length) != 1 or ($rust | length) != 1 {
                error make {msg: $"missing condition variant for repetition ($rep)"}
            }
            let lib = ($lib | first)
            let rust = ($rust | first)
            for item in [$lib $rust] {
                if ($item | select product_version source_sha256 probe_sha256 pg_server_version
                    pgrx_version cpu_method image_id | values | any {|value| $value == '' or $value == 'unknown'}) {
                    error make {msg: 'condition metadata is incomplete'}
                }
            }
            for field in [setup_sha256 run_sha256 check_sha256 pg_server_version pgrx_version cpu_method] {
                if ($lib | get $field) != ($rust | get $field) {
                    error make {msg: $"different measurement condition: ($field), repetition ($rep)"}
                }
            }
        }
    }
    let groups = ($measurements | group-by fixture stage rep | transpose fixture stages | each {|f|
        $f.stages | transpose stage repeats | each {|s|
            $s.repeats | transpose rep variants | each {|r|
                let variants = ($r.variants | get variant | sort)
                if $baseline_only {
                    if $variants != [lib] { error make {msg: $"expected only lib for ($f.fixture)/($s.stage)/($r.rep)"} }
                } else {
                    if $variants != [lib rust] { error make {msg: $"missing comparison for ($f.fixture)/($s.stage)/($r.rep)"} }
                    let lib = ($r.variants | where variant == lib | first)
                    let rust = ($r.variants | where variant == rust | first)
                    if $lib.status != $rust.status or $lib.output_hex != $rust.output_hex {
                        error make {msg: $"result mismatch for ($f.fixture)/($s.stage)/($r.rep)"}
                    }
                }
                {fixture: $f.fixture, stage: $s.stage, rep: $r.rep}
            }
        } | flatten
    } | flatten)
    let summary = ($measurements | group-by fixture stage variant | transpose fixture stages | each {|f|
        $f.stages | transpose stage variants | each {|s|
            $s.variants | transpose variant runs | each {|v|
                let n = ($v.runs | length)
                if $n < 3 { error make {msg: $"need three runs for ($f.fixture)/($s.stage)/($v.variant)"} }
                if (($v.runs.status | uniq | length) != 1) or (($v.runs.output_hex | uniq | length) != 1) {
                    error make {msg: $"unstable result for ($f.fixture)/($s.stage)/($v.variant)"}
                }
                let elapsed = ($v.runs.seconds | math median)
                let cpu = ($v.runs.cpu_seconds | math median)
                {fixture: $f.fixture, stage: $s.stage, variant: $v.variant, runs: $n,
                 seconds_median: $elapsed, cpu_seconds_median: $cpu,
                 backend_cpu_seconds_median: (if $has_backend_cpu {
                     $v.runs.backend_cpu_seconds | math median
                 } else { null }),
                 cores_busy_median: ($v.runs | each {|r| $r.cpu_seconds / $r.seconds} | math median)}
            }
        } | flatten
    } | flatten | sort-by fixture stage variant)
    let output = ($input | path parse)
    let summary_path = ($output.parent | path join $"($output.stem)-summary.csv")
    $summary | to csv | save -f $summary_path
    if not $baseline_only {
        let performance = ($summary | where variant == lib | each {|lib|
            let rust = ($summary | where fixture == $lib.fixture and stage == $lib.stage and variant == rust | first)
            let lib_runs = ($measurements | where fixture == $lib.fixture and stage == $lib.stage and variant == lib | sort-by rep)
            let rust_runs = ($measurements | where fixture == $lib.fixture and stage == $lib.stage and variant == rust | sort-by rep)
            let ratios = ([0 1 2] | each {|i| ($lib_runs | get $i).seconds / ($rust_runs | get $i).seconds})
            let lib_spread = (($lib_runs.seconds | math max) / ($lib_runs.seconds | math min))
            let rust_spread = (($rust_runs.seconds | math max) / ($rust_runs.seconds | math min))
            let status = ($lib_runs | first).status
            let quality = (if not $conditions_verified { 'unverified_conditions' } else if
                $status != 'ok' { 'correctness_only_error' } else if
                $lib.seconds_median < 0.01 or $rust.seconds_median < 0.01 or
                $lib.cpu_seconds_median == 0 or $rust.cpu_seconds_median == 0 {
                    'low_resolution'
                } else if $lib_spread > 1.1 or $rust_spread > 1.1 {
                    'unstable'
                } else if ($ratios | math min) <= 1 and ($ratios | math max) >= 1 {
                    'inconclusive'
                } else { 'consistent_3_runs' })
            {fixture: $lib.fixture, stage: $lib.stage, status: $status,
             lib_seconds_median: $lib.seconds_median, rust_seconds_median: $rust.seconds_median,
             lib_cpu_seconds_median: $lib.cpu_seconds_median,
             rust_cpu_seconds_median: $rust.cpu_seconds_median,
             cpu_speedup_median: (if $rust.cpu_seconds_median > 0 {
                 $lib.cpu_seconds_median / $rust.cpu_seconds_median
             } else { null }),
             lib_backend_cpu_seconds_median: $lib.backend_cpu_seconds_median,
             rust_backend_cpu_seconds_median: $rust.backend_cpu_seconds_median,
             backend_cpu_speedup_median: (if $has_backend_cpu and
                 $rust.backend_cpu_seconds_median > 0 {
                 $lib.backend_cpu_seconds_median / $rust.backend_cpu_seconds_median
             } else { null }),
             speedup_median: ($ratios | math median),
             speedup_min: ($ratios | math min), speedup_max: ($ratios | math max),
             lib_run_spread: $lib_spread, rust_run_spread: $rust_spread,
             quality: $quality}
        } | sort-by fixture stage)
        let performance_path = ($output.parent | path join $"($output.stem)-performance.csv")
        $performance | to csv | save -f $performance_path
        print $"performance: ($performance_path)"
    }
    print $"verified ($groups | length) matched runs; summary: ($summary_path)"
}
