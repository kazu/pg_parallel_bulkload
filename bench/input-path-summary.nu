# Verify identical output first; never include verification-pass timings.
def main [root: path, --verify-only, --size: string] {
    let config = (open --raw ($root | path join config.txt) | lines | parse '{key}={value}' | transpose -r -d)
    mut verified = []
    mut measured = []
    let sizes = ($config.sizes | split row --regex '\s+' | where $it != '')
    if $size != null and $size not-in $sizes { error make {msg: 'size is not in config'} }
    for bytes in (if $size == null { $sizes } else { [$size] }) {
        let meta = (open --raw ($root | path join $"input-($bytes).txt") | lines | parse 'rows={rows} bytes={bytes} seed={seed}' | first)
        for workers in ($config.workers | split row --regex '\s+' | where $it != '') {
            for variant in [old new] {
                let passes = (if $verify_only { [verify] } else { [verify 1 2 3] })
                for pass in $passes {
                    let dir = ($root | path join results $bytes $"($variant)-($workers)" ($pass | into string))
                    if not (($dir | path join exit) | path exists) { error make {msg: $"missing completion: ($dir)"} }
                    if (open --raw ($dir | path join exit) | str trim) != '0' { error make {msg: $"failed case: ($dir)"} }
                    let rows = (open --raw ($dir | path join stages.csv) | from csv --no-infer)
                    if ($rows.stage | sort) != [catalog input_to_fields total] { error make {msg: $"invalid stages: ($dir)"} }
                    for row in $rows {
                        if ($row.records | into int) != ($meta.rows | into int) or ($row.bytes | into int) != ($meta.bytes | into int) or ($row.fields | into int) != 4 * ($meta.rows | into int) {
                            error make {msg: $"incorrect output size: ($dir)"}
                        }
                    }
                    let total = ($rows | where stage == total | first)
                    let parts = ($rows | where stage != total)
                    for col in [seconds cpu_seconds] {
                        let delta = (($parts | get $col | each { into float } | math sum) - ($total | get $col | into float) | math abs)
                        if $delta > 0.000001 { error make {msg: $"noncontiguous intervals: ($dir)"} }
                    }
                    if $pass == verify {
                        $verified = ($verified | append {bytes: $bytes, variant: $variant, workers: $workers, records: $total.records, fields: $total.fields, frames: $total.frames, digest: $total.digest})
                    } else {
                        if $total.digest != '0000000000000000' { error make {msg: $"verification work in timed case: ($dir)"} }
                        $measured = ($measured | append ($rows | each {|r|
                            {bytes: $bytes, variant: $variant, workers: ($workers | into int), repeat: ($pass | into int), stage: $r.stage,
                             seconds: ($r.seconds | into float), cpu_seconds: ($r.cpu_seconds | into float), cpu_percent: ($r.cpu_percent | into float), frames: ($r.frames | into int)}
                        }))
                    }
                }
            }
        }
        let signatures = ($verified | where bytes == $bytes | select records fields frames digest | uniq)
        if ($signatures | length) != 1 { error make {msg: $"field data/offset digest mismatch for ($bytes)"} }
    }
    $verified | to csv | save -f ($root | path join input-path-verified.csv)
    if $verify_only { print 'verified identical records, fields, transformed bytes and field offsets'; return }
    $measured | to csv | save -f ($root | path join input-path-runs.csv)
    $measured | group-by bytes variant workers stage | transpose bytes variants | each {|b|
        $b.variants | transpose variant workers | each {|v|
            $v.workers | transpose workers stages | each {|w|
                $w.stages | transpose stage runs | each {|s|
                    {bytes: $b.bytes, variant: $v.variant, workers: ($w.workers | into int), stage: $s.stage, n: ($s.runs | length),
                     seconds_median: ($s.runs.seconds | math median), cpu_seconds_median: ($s.runs.cpu_seconds | math median),
                     cpu_percent_median: ($s.runs.cpu_percent | math median)}
                }
            } | flatten
        } | flatten
    } | flatten | sort-by bytes workers variant stage | to csv | save -f ($root | path join input-path-summary.csv)
    print $"verified ($verified | length) cases; summarized ($measured | length) measured stage rows"
}
