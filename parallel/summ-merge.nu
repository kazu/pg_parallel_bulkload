# A merge-scale.nu suite (one CPU budget, the indexes table, 3 repeats):
# per repeat the baseline's wall clock and, per MERGE_WORKERS value, the
# candidate's wall clock and stage line.  argv: <suite dir> <stage> <m>...
use procstat.nu *

def main [suite: string, out: string, stage: int, ...ms: int] {
    let lines = (rg -N "ppbl load:" $"($suite)/db.log" | lines | each {|l|
        $l | parse -r 'ppbl load: (?<workers>\d+) workers, (?<rows>\d+) rows; frames (?<frames>\d+) \(read (?<read>[\d.]+) s, decompress (?<decompress>[\d.]+) s\), sample (?<sample>[\d.]+) s, placed (?<placed>[\d.]+) s, indexes (?<indexes>[\d.]+) s \(merge (?<merge>[\d.]+) s, join (?<join>[\d.]+) s, reindex (?<reindex>[\d.]+) s\), total (?<total>[\d.]+) s;.*busy: placed (?<busy_placed>[\d.]+) cores, merge (?<busy_merge>[\d.]+) cores, join (?<busy_join>[\d.]+) cores; runs (?<runs_min>\d+)\.\.(?<runs_max>\d+), jobs (?<jobs>\d+) \(max (?<job_max>[\d.]+) s at index (?<slow_index>\d+) range (?<slow_range>\d+), avg (?<job_avg>[\d.]+) s\), window (?<window_kib>\d+) KiB' | first
    })
    let expected = (3 * ($ms | length))
    if ($lines | length) != $expected { error make { msg: $"expected ($expected) stage lines, got ($lines | length)" } }
    let secs = {|d| open --raw $"($d)/load.seconds" | str trim | into float }
    mut rows = []
    mut i = 0
    for rep in [1 2 3] {
        let bdir = $"($suite)/baseline/minimal-indexes-direct-($stage)-($rep)"
        let pgb = (do $secs $bdir)
        for m in $ms {
            let c = ($lines | get $i)
            let cdir = $"($suite)/candidate-m($m)/minimal-indexes-direct-($stage)-($rep)"
            $i = $i + 1
            $rows = ($rows | append ({
                rep: $rep, m: $m, pgb_wall: $pgb,
                ppbl_wall: (do $secs $cdir),
                workers: ($c.workers | into int), sample: ($c.sample | into float), placed: ($c.placed | into float),
                indexes: ($c.indexes | into float), merge: ($c.merge | into float), join: ($c.join | into float),
                reindex: ($c.reindex | into float),
                total: ($c.total | into float), busy_placed: ($c.busy_placed | into float),
                busy_merge: ($c.busy_merge | into float), busy_join: ($c.busy_join | into float),
                jobs: ($c.jobs | into int), job_max: ($c.job_max | into float), job_avg: ($c.job_avg | into float),
                slow_index: ($c.slow_index | into int), slow_range: ($c.slow_range | into int),
                runs_min: ($c.runs_min | into int), runs_max: ($c.runs_max | into int), window_kib: ($c.window_kib | into int),
            } | merge (procstat columns $bdir $cdir)))
        }
    }
    let saved = $rows
    let avg = {|m, c| $saved | where m == $m | get $c | math avg }
    $ms | each {|m|
        $"| ($m) | ((do $avg $m pgb_wall) | math round -p 3) | ((do $avg $m ppbl_wall) | math round -p 3) | ((do $avg $m placed) | math round -p 3) | ((do $avg $m indexes) | math round -p 3) | ((do $avg $m merge) | math round -p 3) | ((do $avg $m join) | math round -p 3) | ((do $avg $m total) | math round -p 3) | ((do $avg $m busy_merge) | math round -p 2) |"
    } | str join (char nl) | print
    # the machine's cores over the load (every core, from /proc/stat) and the jobs
    print ""
    print "| M | pgb busy cores | ppbl busy cores | pgb cores>50% | ppbl cores>50% | jobs | runs min..max | job max / avg s | window KiB |"
    print "|---|---|---|---|---|---|---|---|---|"
    $ms | each {|m|
        let items = ($saved | where m == $m)
        $"| ($m) | ((do $avg $m pgb_host_busy) | math round -p 2) | ((do $avg $m ppbl_host_busy) | math round -p 2) | ((do $avg $m pgb_cores_half) | math round -p 1) | ((do $avg $m ppbl_cores_half) | math round -p 1) | ((do $avg $m jobs) | math round -p 0) | ($items | get runs_min | math min)..($items | get runs_max | math max) | ((do $avg $m job_max) | math round -p 3) / ((do $avg $m job_avg) | math round -p 3) | ($items | get window_kib | math max) |"
    } | str join (char nl) | print
    $saved | save -f $out
}
