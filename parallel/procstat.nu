# Per-core CPU use of the whole machine over one bench case, from the
# /proc/stat snapshots bench/case.sh takes around the load
# (load-stat-before, load-stat-after): a core's busy fraction is
# 1 - (idle + iowait) / all over the interval.

# One row per core: { cpu, busy }.
export def "procstat per-core" [dir: string] {
    let snap = {|f|
        open --raw $"($dir)/($f)" | lines | where $it =~ '^cpu[0-9]' | each {|l|
            let w = ($l | split row ' ' | where $it != '')
            let v = ($w | skip 1 | first 8 | each {|x| $x | into int })
            { cpu: ($w | first), idle: (($v | get 3) + ($v | get 4)), all: ($v | math sum) }
        }
    }
    let a = (do $snap load-stat-before)
    let b = (do $snap load-stat-after)
    $a | zip $b | each {|p|
        let all = ($p.1.all - $p.0.all)
        let busy = (if $all == 0 { 0.0 } else { 1.0 - (($p.1.idle - $p.0.idle) / $all) })
        { cpu: $p.0.cpu, busy: $busy }
    }
}

# The cores' busy fractions summed: cores busy on the whole machine.
export def "procstat busy-cores" [dir: string] {
    procstat per-core $dir | get busy | math sum
}

# How many cores were busy more than `frac` of the interval.
export def "procstat cores-over" [dir: string, frac: float] {
    procstat per-core $dir | where busy > $frac | length
}

# The cores' busy fractions as one string, e.g. "0.98 0.97 0.02 ...".
export def "procstat cores-text" [dir: string] {
    procstat per-core $dir | get busy | each {|b| $b | math round -p 2 | into string } | str join ' '
}

# A bench row's CPU columns for the baseline's and the candidate's case dirs.
export def "procstat columns" [bdir: string, cdir: string] {
    {
        pgb_host_busy: (procstat busy-cores $bdir), ppbl_host_busy: (procstat busy-cores $cdir),
        pgb_cores_half: (procstat cores-over $bdir 0.5), ppbl_cores_half: (procstat cores-over $cdir 0.5),
        pgb_cores: (procstat cores-text $bdir), ppbl_cores: (procstat cores-text $cdir),
    }
}
