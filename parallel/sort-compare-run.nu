use std/assert

# Run the serial preparation/measurement or the eight-backend measurement.
# The serial run creates the schema, indexes and SQL entry point used by --parallel.
const compose_file = 'docker/parallel/sort-bench-compose.yaml'
const sql_file = 'parallel/sort-compare.sql'
const timeout_seconds = 7200

def compose [args: list<string>] {
    do { ^docker compose -f $compose_file ...$args } | complete
}

def checked [args: list<string>, output: string] {
    ^docker compose -f $compose_file ...$args o+e> $output
    if $env.LAST_EXIT_CODE != 0 {
        error make {msg: $"docker compose ($args | str join ' ') failed with ($env.LAST_EXIT_CODE); see ($output)"}
    }
}

def snapshot [args: list<string>, output: string] {
    let result = (compose $args)
    $result.stdout | save -f $output
    if $result.exit_code != 0 {
        error make {msg: $"snapshot failed with ($result.exit_code): ($result.stderr)"}
    }
}

def environment [parallel: bool] {
    let pg = (if $parallel { [] } else { [(["exec" "-T" "db" "uname" "-a"])] })
    let commands = ($pg | append [
        ["exec" "-T" "db" "cat" "/sys/fs/cgroup/cpu.max" "/sys/fs/cgroup/memory.max"]
        ["exec" "-T" "db" "postgres" "--version"]
        ["exec" "-T" "db" "sha256sum" "/usr/lib/postgresql/18/lib/ppbl_sort_compare.so"]
    ])
    $commands | each {|args|
        let result = (compose $args)
        if $result.exit_code != 0 {
            error make {msg: $"environment capture failed: ($result.stderr)"}
        }
        $result.stdout
    } | str join ''
}

def serial [out: string] {
    checked ["build" "db"] $"($out)/build.log"
    checked ["up" "-d" "--wait" "--no-build" "db"] $"($out)/start.log"
    checked ["exec" "-T" "-u" "postgres" "db" "psql" "-X" "-q" "-v" "ON_ERROR_STOP=1" "-d" "postgres" "-c" "DROP SCHEMA IF EXISTS sort_compare CASCADE"] $"($out)/reset.log"
    environment false | save -f $"($out)/environment.txt"
    snapshot ["exec" "-T" "db" "cat" "/proc/stat"] $"($out)/load-stat-before"
    ^timeout $"($timeout_seconds)s" docker compose -f $compose_file exec -T -u postgres db /usr/bin/time -v psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /bench/sort-compare.sql o> $"($out)/results.csv" e> $"($out)/run.log"
    if $env.LAST_EXIT_CODE != 0 {
        error make {msg: $"serial measurement failed with ($env.LAST_EXIT_CODE); see ($out)/run.log"}
    }
}

def parallel [out: string] {
    $env.SORT_BENCH_CPUS = '8'
    checked ["up" "-d" "--wait" "--no-build" "db"] $"($out)/start.log"
    environment true | save -f $"($out)/environment.txt"
    snapshot ["exec" "-T" "db" "cat" "/proc/stat"] $"($out)/load-stat-before"
    snapshot ["exec" "-T" "db" "cat" "/sys/fs/cgroup/cpu.stat"] $"($out)/cpu-before"
    let query = (open --raw $sql_file | lines | last)
    assert ($query | str starts-with '\copy')
    1..8 | each {|worker| rm -f $"($out)/worker-($worker).status" } | ignore
    let started = (date now | format date '%s.%f')
    let jobs = (1..8 | each {|worker|
        let csv = $"($out)/worker-($worker).csv"
        let log = $"($out)/worker-($worker).log"
        let status = $"($out)/worker-($worker).status"
        job spawn {
            let code = (try {
                ($query + (char nl)) | ^timeout $"($timeout_seconds)s" docker compose -f $compose_file exec -T -u postgres db psql -X -q -v ON_ERROR_STOP=1 -d postgres o> $csv e> $log
                0
            } catch {|e| $e.exit_code? | default 1 })
            $code | into string | save -f $status
        }
    })
    let deadline = ((date now) + (($timeout_seconds + 30) * 1sec))
    loop {
        let completed = (1..8 | where {|worker| $"($out)/worker-($worker).status" | path exists } | length)
        if $completed == 8 { break }
        let running = (job list | get id)
        let lost = (1..8 | zip $jobs | where {|pair|
            (not ($"($out)/worker-($pair.0).status" | path exists)) and (not ($pair.1 in $running))
        })
        if ($lost | length) > 0 {
            $jobs | each {|id| try { job kill $id }} | ignore
            error make {msg: $"worker jobs ended without status: ($lost)"}
        }
        if (date now) > $deadline {
            $jobs | each {|id| try { job kill $id }} | ignore
            error make {msg: 'eight-backend measurement timed out'}
        }
        sleep 1sec
    }
    let ended = (date now | format date '%s.%f')
    $"($started) ($ended)\n" | save -f $"($out)/interval.txt"
    let statuses = (1..8 | each {|worker| open --raw $"($out)/worker-($worker).status" | str trim | into int })
    if ($statuses | any {|code| $code != 0 }) {
        error make {msg: $"eight-backend measurement failed: ($statuses); see worker logs"}
    }
}

def pg18-source [context: string] {
    let source = ($context | path expand)
    if not ($source | path exists) {
        error make {msg: $"PG18 source context does not exist: ($source)"}
    }
    let features = (open $"($source)/loader/Cargo.toml" | get features)
    if ('pg18' not-in $features.default) or (not ('pg18' in ($features | columns))) {
        error make {msg: $"source context is not a PG18 loader: ($source)"}
    }
    {path: $source, image: 'ppbl-sort-compare:pg18-nu'}
}

def main [--parallel, --pg18-context: string] {
    cd ($env.FILE_PWD | path dirname)
    let source = (pg18-source (if $pg18_context == null { '../050-rust-pg18' } else { $pg18_context }))
    $env.SORT_BENCH_CONTEXT = $source.path
    $env.SORT_BENCH_IMAGE = $source.image
    $env.SORT_BENCH_DOCKERFILE = ($env.PWD | path join 'docker/parallel/sort-bench.Dockerfile')
    let out = (if $parallel { 'tmp/sort-compare-8' } else { 'tmp/sort-compare' })
    mkdir $out
    let result = (try {
        if $parallel { parallel $out } else { serial $out }
        {ok: true, message: ''}
    } catch {|e| {ok: false, message: $e.msg} })
    try { snapshot ["exec" "-T" "db" "cat" "/proc/stat"] $"($out)/load-stat-after" }
    if $parallel {
        try { snapshot ["exec" "-T" "db" "cat" "/sys/fs/cgroup/cpu.stat"] $"($out)/cpu-after" }
    }
    try { checked ["logs" "--no-color" "db"] $"($out)/db.log" }
    try { checked ["stop" "-t" "5" "db"] $"($out)/stop.log" }
    if not $result.ok { error make {msg: $result.message} }
    ^nu parallel/sort-compare.nu $out (if $parallel { 8 } else { 1 })
    if $env.LAST_EXIT_CODE != 0 { error make {msg: 'sort summary validation failed'} }
}
