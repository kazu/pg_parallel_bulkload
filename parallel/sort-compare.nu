use procstat.nu *
use std/assert
def main [root: string = 'tmp/sort-compare', workers: int = 1] {
    let rows = (if $workers == 1 { open $"($root)/results.csv" } else {
        glob $"($root)/worker-*.csv" | each {|p| open $p } | flatten
    })
    assert (($rows | length) == (1440 * $workers))
    assert ($rows | all {|r| $r.equal == 't' })
    $rows | group-by shape direction entries pattern nulls --to-table | each {|g|
        assert (($g.items | length) == (6 * $workers))
        let p = ($g.items.pg_seconds | each { into float } | math median)
        let r = ($g.items.rust_seconds | each { into float } | math median)
        let e = ($g.items.encode_seconds | each { into float } | math median)
        {
            shape: $g.shape, direction: $g.direction, entries: $g.entries,
            pattern: $g.pattern, nulls: $g.nulls, n: ($g.items | length),
            pg_ms: ($p * 1000), rust_ms: ($r * 1000), encode_ms: ($e * 1000),
            speedup: ($p / $r), speedup_with_encode: ($p / ($r + $e)),
            pg_cores: (if $workers == 1 { $g.items.pg_cores | each { into float } | math median } else { null }),
            rust_cores: (if $workers == 1 { $g.items.rust_cores | each { into float } | math median } else { null })
        }
    } | to csv | save -f $"($root)/summary.csv"
    procstat per-core $root | to csv | save -f $"($root)/host-cores.csv"
}
