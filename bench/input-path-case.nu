# Run the input-only SQL probe inside the benchmark container.
def checked [args: list<string>] {
    let result = (run-external $args.0 ...($args | skip 1) | complete)
    if $result.exit_code != 0 {
        $"($result.exit_code)\n" | save -f $env.INPUT_PATH_CASE_EXIT
        error make {msg: $"command failed (($result.exit_code)): ($args | str join ' '): ($result.stderr)"}
    }
    $result.stdout
}

def run-case [config: record] {
    let destination = $config.destination
    checked [psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /bench/input-path.sql] | ignore
    checked [psql -X -q -v ON_ERROR_STOP=1 -d postgres -c CHECKPOINT] | ignore
    let input = '/bench-data/csv-input.seek.zst'
    checked [/bench-data/generate evict $input] | ignore
    checked [fincore $input] | save -f ($destination | path join input-cache.txt)
    open --raw /sys/fs/cgroup/io.stat | save -f ($destination | path join load-io-before)
    open --raw /sys/fs/cgroup/cpu.stat | save -f ($destination | path join load-cpu-before)
    open --raw /proc/stat | save -f ($destination | path join load-stat-before)
    let started = (date now)
    let sql = (["SELECT * FROM public.bench_input_path('" $input "'," ($config.workers | into string) ',' ($config.affinity | into string) ',' ($config.verify | into string) ')'] | str join '')
    let stages = (checked [psql -X -q -v ON_ERROR_STOP=1 -d postgres --csv -c $sql])
    let finished = (date now)
    $stages | save -f ($destination | path join stages.csv)
    open --raw /sys/fs/cgroup/io.stat | save -f ($destination | path join load-io-after)
    open --raw /sys/fs/cgroup/cpu.stat | save -f ($destination | path join load-cpu-after)
    open --raw /proc/stat | save -f ($destination | path join load-stat-after)
    let measurement = {seconds: (($finished - $started) / 1sec), stages: ($destination | path join stages.csv)}
    checked [printf '%.6f\n' ($measurement.seconds | into string)] | save -f ($destination | path join command.seconds)
    $measurement
}

def main [workers: int, affinity: bool, verify: bool, destination: path] {
    if $workers not-in [1 2 4 8 16] { error make {msg: 'workers must be 1, 2, 4, 8 or 16'} }
    mkdir $destination
    $env.INPUT_PATH_CASE_EXIT = ($destination | path join exit)
    let config = {workers: $workers, affinity: $affinity, verify: $verify, destination: $destination}
    let outcome = (try { {ok: true, result: (run-case $config)} } catch {|err| {ok: false, error: $err.msg} })
    if $outcome.ok {
        "0\n" | save -f ($destination | path join exit)
    } else {
        if not ($env.INPUT_PATH_CASE_EXIT | path exists) { "1\n" | save -f $env.INPUT_PATH_CASE_EXIT }
        print --stderr $outcome.error
        exit (open --raw $env.INPUT_PATH_CASE_EXIT | str trim | into int)
    }
}
