#!/usr/bin/env nu

def wait-marker [path: string, failed: string] {
    while not ($path | path exists) {
        if ($failed | path exists) { error make {msg: $"profile case exited before ($path)"} }
        sleep 50ms
    }
}

def process-pid [needle: string] {
    let listing = (do { ^ps -eo pid=,args= } | complete)
    if $listing.exit_code != 0 { error make {msg: $listing.stderr} }
    let matching = ($listing.stdout | lines | where {|line| $line | str contains $needle})
    if ($matching | length) != 1 { error make {msg: $"expected one profile process for ($needle), found ($matching | length)"} }
    $matching | first | str trim | split row ' ' | where $it != '' | first | into int
}

def interrupt-process [pid: int] {
    ^kill -INT $pid
    for attempt in 1..40 {
        if not ($"/proc/($pid)" | path exists) { return }
        sleep 50ms
    }
    error make {msg: $"profile process ($pid) did not exit"}
}

def main [kind: string, loader: string, stage: int, repeat: int] {
    let suite = ($env.BENCH_SUITE? | default 'profile')
    let wal_result = (do { ^runuser -u postgres -- psql -X -Atc 'SHOW wal_level' } | complete)
    if $wal_result.exit_code != 0 { error make {msg: $wal_result.stderr} }
    let wal = ($wal_result.stdout | str trim)
    let destination = $"/bench-data/results/($suite)/($wal)-($kind)-($loader)-($stage)-($repeat)"
    if ($"($destination)/result.csv" | path exists) {
        let saved = (do { ^runuser -u postgres -- env $"BENCH_SUITE=($suite)" nu /bench/case.nu $kind $loader ($stage | into string) ($repeat | into string) } | complete)
        print -n $saved.stdout
        if $saved.exit_code != 0 { error make {msg: $saved.stderr} }
        return
    }
    mkdir $destination
    ^chown postgres:postgres $destination
    let case_exit = $"($destination)/case.exit"
    rm -f $case_exit
    let case_job = (job spawn -k {
        let result = (do { ^runuser -u postgres -- env $"BENCH_SUITE=($suite)" MEASURE_PROFILE=1 nu /bench/case.nu $kind $loader ($stage | into string) ($repeat | into string) } | complete)
        $result.stdout | save -f $"($destination)/case.stdout"
        $result.stderr | save -f $"($destination)/case.stderr"
        $"($result.exit_code)\n" | save -f $case_exit
    })
    wait-marker $"($destination)/load.ready" $case_exit
    let postmaster = (open --raw $"($env.PGDATA)/postmaster.pid" | lines | first | str trim)
    let perf_job = (job spawn -k {
        let result = (do { ^perf record -e cpu-clock:u -F 49 -g --call-graph fp -z -p $postmaster -o $"($destination)/perf.data" } | complete)
        $result.stdout | save -f $"($destination)/perf.log"
        $result.stderr | save --append $"($destination)/perf.log"
    })
    let trace_job = (job spawn -k {
        let result = (do { ^strace -f -c -w -e trace=fsync,fdatasync,write,pwrite64,read,pread64 -p $postmaster -o $"($destination)/syscalls.txt" } | complete)
        $result.stdout | save -f $"($destination)/strace.log"
        $result.stderr | save --append $"($destination)/strace.log"
    })
    sleep 200ms
    let perf_pid = (process-pid $"-o ($destination)/perf.data")
    let trace_pid = (process-pid $"-o ($destination)/syscalls.txt")
    touch $"($destination)/load.go"
    wait-marker $"($destination)/load.done" $case_exit
    interrupt-process $perf_pid
    interrupt-process $trace_pid
    try { job kill $perf_job } catch { }
    try { job kill $trace_job } catch { }
    let flat_status = (try { ^perf report --stdio --no-children --call-graph none --percent-limit 0 -i $"($destination)/perf.data" o> $"($destination)/perf-flat.txt" e> $"($destination)/perf-report.err"; 0 } catch {|failure| $failure.exit_code? | default 1 })
    if $flat_status != 0 { error make {msg: $"perf flat report failed: ($flat_status)"} }
    let stacks_status = (try { ^perf report --stdio --call-graph graph,0.5 --percent-limit 0.5 -i $"($destination)/perf.data" o> $"($destination)/perf-stacks.txt" e>> $"($destination)/perf-report.err"; 0 } catch {|failure| $failure.exit_code? | default 1 })
    if $stacks_status != 0 { error make {msg: $"perf stack report failed: ($stacks_status)"} }
    touch $"($destination)/profile.done"
    while not ($case_exit | path exists) { sleep 50ms }
    let status = (open --raw $case_exit | str trim | into int)
    if $status != 0 { error make {msg: $"profile case failed: ($status)"} }
    try { job kill $case_job } catch { }
}
