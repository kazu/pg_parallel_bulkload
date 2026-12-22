# The stage table of a parallel/scale.nu suite (candidate) against a
# parallel/pgb-stages.nu suite (baseline), as notes/T5.md 10 lays it out;
# argv: <scale suite dir> <pgb-stages dir> <out csv>
use procstat.nu *

def main [scale: string, pgb: string, out: string] {
    let kinds = [narrow toast indexes]
    let start = ($scale | path basename | parse -r 'T(?<t>\d{6})Z' | get t.0)
    let lines = (rg -N "ppbl load:" $"($scale)/db.log" | lines | each {|l|
        $l | parse -r '\| (?<ts>\S+ \S+) UTC \[\d+\] LOG:  (?:00000: )?ppbl load: (?<workers>\d+) workers, (?<rows>\d+) rows; read (?<read>[\d.]+) s, sample (?<sample>[\d.]+) s, placed (?<placed>[\d.]+) s, indexes (?<indexes>[\d.]+) s \(merge (?<merge>[\d.]+) s, join (?<join>[\d.]+) s, reindex (?<reindex>[\d.]+) s\), total (?<total>[\d.]+) s;.*busy: placed (?<busy_placed>[\d.]+) cores, merge (?<busy_merge>[\d.]+) cores, join (?<busy_join>[\d.]+) cores; runs (?<runs_min>\d+)\.\.(?<runs_max>\d+), jobs (?<jobs>\d+) \(max (?<job_max>[\d.]+) s at index (?<slow_index>\d+) range (?<slow_range>\d+), avg (?<job_avg>[\d.]+) s\), window (?<window_kib>\d+) KiB(?:; heap extents (?<heap_extents>\d+), cover wait (?<cover_wait>[\d.]+) s, pwrite (?<pwrite>[\d.]+) s(?:, fsync (?<fsync>[\d.]+) s)?)?(?:; runs sort (?<runs_sort>[\d.]+) s, write (?<runs_write>[\d.]+) s, (?<runs_mib>\d+) MiB)?(?:; workers start \+(?<ws_first>[\d.]+)\.\.\+(?<ws_last>[\d.]+) s, done -(?<wd_first>[\d.]+)\.\.-(?<wd_last>[\d.]+) s)?' | first
    } | where {|r| ($r.ts | str replace -a ':' '' | split row ' ' | get 1 | str substring 0..5) >= $start })
    if ($lines | length) != 45 { error make { msg: $"expected 45 candidate stage lines, got ($lines | length)" } }
    let usage = {|d, f| open --raw $"($d)/($f)" | lines | parse '{k} {v}' | where k == usage_usec | get v.0 | into int }
    let busy = {|d| (((do $usage $d load-cpu-after) - (do $usage $d load-cpu-before)) / 1e6) / (open --raw $"($d)/load.seconds" | str trim | into float) }
    mut rows = []
    mut i = 0
    for cores in [1 2 4 8 16] {
        for rep in [1 2 3] {
            for kind in $kinds {
                let c = ($lines | get $i)
                $i = $i + 1
                let cdir = $"($scale)/($cores)-candidate/minimal-($kind)-direct-0-($rep)"
                let bdir = $"($scale)/($cores)-baseline/minimal-($kind)-direct-0-($rep)"
                let g = (open --raw $"($pgb)/($cores)-($kind)-($rep).log" | lines | parse -r '^INFO:    (?<k>\w+)\s*: (?<v>[\d.]+)' | first 9 | reduce -f {} {|it, acc| $acc | insert $it.k ($it.v | into float) })
                let expect_rows = (if $kind == toast { 1021 } else { 268509 })
                if ($c.rows | into int) != $expect_rows { error make { msg: $"line ($i): kind ($kind) but rows ($c.rows)" } }
                $rows = ($rows | append ({
                    cores: $cores, kind: $kind, rep: $rep, ppbl_workers: ($c.workers | into int),
                    pgb_to_run: ($g.INIT + $g.READER + $g.WRITER + $g.RESET + $g.FLUSH),
                    ppbl_to_run: ($c.placed | into float),
                    ppbl_sample: ($c.sample | into float),
                    pgb_index: ($g.MERGE + $g.INDEX),
                    ppbl_index: ($c.indexes | into float),
                    ppbl_merge: ($c.merge | into float),
                    ppbl_join: ($c.join | into float),
                    ppbl_reindex: ($c.reindex | into float),
                    pgb_total: ($g.INIT + $g.READER + $g.WRITER + $g.RESET + $g.FLUSH + $g.MERGE + $g.INDEX + $g.REINDEX + $g.FINI),
                    ppbl_total: ($c.total | into float),
                    pgb_wall: (open --raw $"($bdir)/load.seconds" | str trim | into float),
                    ppbl_wall: (open --raw $"($cdir)/load.seconds" | str trim | into float),
                    pgb_cores_busy: (do $busy $bdir),
                    ppbl_cores_busy: (do $busy $cdir),
                    ppbl_busy_to_run: ($c.busy_placed | into float),
                    ppbl_busy_merge: ($c.busy_merge | into float),
                    ppbl_busy_join: ($c.busy_join | into float),
                    ppbl_jobs: ($c.jobs | into int), ppbl_job_max: ($c.job_max | into float), ppbl_job_avg: ($c.job_avg | into float),
                    ppbl_slow_index: ($c.slow_index | into int), ppbl_slow_range: ($c.slow_range | into int),
                    ppbl_runs_min: ($c.runs_min | into int), ppbl_runs_max: ($c.runs_max | into int), ppbl_window_kib: ($c.window_kib | into int),
                    # the heap writers' extents, coverage waits and pwrite time (summed over the workers)
                    ppbl_heap_extents: ($c.heap_extents | default "0" | into int),
                    ppbl_cover_wait: ($c.cover_wait | default "0" | into float), ppbl_pwrite: ($c.pwrite | default "0" | into float),
                    ppbl_fsync: ($c.fsync | default "0" | into float),
                    # the workers' sorting and run writing (summed over the workers), and the runs' bytes
                    ppbl_runs_sort: ($c.runs_sort | default "0" | into float), ppbl_runs_write: ($c.runs_write | default "0" | into float),
                    ppbl_runs_mib: ($c.runs_mib | default "0" | into int),
                    # the loading workers' first slot after the start and last flush before placed: first and last worker
                    ppbl_start_first: ($c.ws_first | default "0" | into float), ppbl_start_last: ($c.ws_last | default "0" | into float),
                    ppbl_done_first: ($c.wd_first | default "0" | into float), ppbl_done_last: ($c.wd_last | default "0" | into float),
                } | merge (procstat columns $bdir $cdir)))
            }
        }
    }
    $rows | save -f $out
    let saved = $rows
    let table = ([1 2 4 8 16] | each {|cores| $kinds | each {|kind|
        let items = ($saved | where cores == $cores and kind == $kind)
        let m = {|c| ($items | get $c | math avg) }
        $"| ($cores)-($kind) | (do $m pgb_to_run | math round -p 3) | (do $m ppbl_to_run | math round -p 3) | (do $m ppbl_sample | math round -p 3) | (do $m pgb_index | math round -p 3) | (do $m ppbl_index | math round -p 3) | (do $m ppbl_merge | math round -p 3) | (do $m ppbl_join | math round -p 3) | (do $m pgb_total | math round -p 3) | (do $m ppbl_total | math round -p 3) | (do $m pgb_cores_busy | math round -p 2) | (do $m ppbl_busy_to_run | math round -p 2) | (do $m ppbl_busy_merge | math round -p 2) | (do $m ppbl_busy_join | math round -p 2) |"
    } } | flatten)
    print ($table | str join (char nl))
    # the machine's cores over the load (every core, from /proc/stat) and the jobs
    print ""
    print "| CPU-表 | pgb busy cores | ppbl busy cores | pgb cores>50% | ppbl cores>50% | ppbl jobs | runs min..max | job max / avg s | window KiB | heap extents | cover wait s | pwrite s | fsync s | runs sort s | runs write s | runs MiB | workers start +first..+last s | done -first..-last s |"
    print "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
    [1 2 4 8 16] | each {|cores| $kinds | each {|kind|
        let items = ($saved | where cores == $cores and kind == $kind)
        let m = {|c| ($items | get $c | math avg) }
        $"| ($cores)-($kind) | (do $m pgb_host_busy | math round -p 2) | (do $m ppbl_host_busy | math round -p 2) | (do $m pgb_cores_half | math round -p 1) | (do $m ppbl_cores_half | math round -p 1) | (do $m ppbl_jobs | math round -p 0) | ($items | get ppbl_runs_min | math min)..($items | get ppbl_runs_max | math max) | (do $m ppbl_job_max | math round -p 3) / (do $m ppbl_job_avg | math round -p 3) | ($items | get ppbl_window_kib | math max) | ($items | get ppbl_heap_extents | first) | (do $m ppbl_cover_wait | math round -p 3) | (do $m ppbl_pwrite | math round -p 3) | (do $m ppbl_fsync | math round -p 3) | (do $m ppbl_runs_sort | math round -p 3) | (do $m ppbl_runs_write | math round -p 3) | ($items | get ppbl_runs_mib | math max) | +(do $m ppbl_start_first | math round -p 3)..+(do $m ppbl_start_last | math round -p 3) | -(do $m ppbl_done_first | math round -p 3)..-(do $m ppbl_done_last | math round -p 3) |"
    } } | flatten | str join (char nl)
}
