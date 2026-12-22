#!/usr/bin/env nu

def capture [argv: list<string>, log: string] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $"($result.stdout)($result.stderr)" | save -f $log
    $result
}

def read_wbytes [path: string] {
    open --raw $path | lines | each {|line|
        let words = ($line | split row ' ' | where $it != '')
        let writes = ($words | where $it =~ '^wbytes=')
        if ($writes | is-empty) { null } else {
            let write = ($writes | first | split row '=' | last | into int)
            {device: ($words | first), write_bytes: $write}
        }
    }
}

def summarize_io [destination: string] {
    for before_path in (glob ($destination | path join 'integrity/*/*-vacuum-io-before')) {
        let after_path = ($before_path | str replace -r '-before$' '-after')
        let csv_path = ($before_path | str replace -r '-before$' '.csv')
        let before = (read_wbytes $before_path)
        let after = (read_wbytes $after_path)
        let rows = ($after | each {|a|
            let old = ($before | where device == $a.device | get -o 0.write_bytes | default 0)
            {device: $a.device, write_bytes: ($a.write_bytes - $old)}
        })
        $rows | to csv | save -f $csv_path
    }
}

def main [] {
    let started = (date now)
    let destination = ($env.PARITY_RESULTS? | default 'tmp/t2-results')
    let loader = ($env.PARITY_LOADER? | default '/usr/lib/postgresql/18/bin/pg_bulkload')
    $env.WAL_LEVEL = 'minimal'
    $env.PARITY_LOADER = $loader
    $env.PARITY_RESULTS = $destination
    let compose = ['docker' 'compose' '-p' 'ppbl-t2' '-f' 'docker/parity/compose.yaml']
    mkdir $destination
    mut failures = 0
    let base_build = (capture ['docker' 'compose' '-p' 'ppbl-t2-base' '-f' 'docker/bench/compose.yaml' 'build' 'db'] ($destination | path join 'base-build.log'))
    if $base_build.exit_code == 0 {
        let build = (capture ($compose ++ ['build' 'db']) ($destination | path join 'build.log'))
        if $build.exit_code == 0 {
            let up = (capture ($compose ++ ['up' '-d' '--wait' 'db']) ($destination | path join 'up.log'))
            if $up.exit_code == 0 {
                let chown = (capture ($compose ++ ['exec' '-T' 'db' 'chown' 'postgres:postgres' '/parity-data' '/bench-data']) ($destination | path join 'chown.log'))
                if $chown.exit_code != 0 { $failures += 1 }
                let manifest = (capture ($compose ++ ['exec' '-T' '-u' 'postgres' 'db' 'nu' '/parity/manifest.nu']) ($destination | path join 'manifest.log'))
                if $manifest.exit_code != 0 { $failures += 1 }
                for step in ['selftest' 'regression'] {
                    let interpreter = if $step == 'regression' {'nu'} else {'bash'}
                    let extension = if $step == 'regression' {'nu'} else {'sh'}
                    let result = (capture ($compose ++ ['exec' '-T' '-u' 'postgres' '-e' 'PARITY_LOADER' 'db' 'timeout' '180s' $interpreter $"/parity/($step).($extension)"]) ($destination | path join $"($step).log"))
                    if $result.exit_code != 0 { $failures += 1 }
                }
                for step in [
                    {name: integrity, argv: ['nu' 'parity/integrity-run.nu']}
                    {name: crash, argv: ['bash' 'parity/crash.sh']}
                    {name: scale, argv: ['nu' 'bench/scale.nu']}
                ] {
                    let result = (capture $step.argv ($destination | path join $"($step.name).log"))
                    if $result.exit_code != 0 { $failures += 1 }
                }
            } else { $failures += 1 }
        } else { $failures += 1 }
    } else { $failures += 1 }
    let stop = (capture ($compose ++ ['stop' '-t' '5' 'db']) ($destination | path join 'stop.log'))
    if $stop.exit_code != 0 { $failures += 1 }
    let ps = (capture ($compose ++ ['ps' '-aq' 'db']) ($destination | path join 'container.log'))
    if $ps.exit_code == 0 and ($ps.stdout | str trim) != '' {
        let container = ($ps.stdout | str trim)
        let copy = (capture ['docker' 'cp' $"($container):/parity-data/." $"($destination)/"] ($destination | path join 'copy.log'))
        if $copy.exit_code == 0 { summarize_io $destination } else { $failures += 1 }
    } else { $failures += 1 }
    let status = if $failures == 0 {0} else {1}
    let elapsed = (((date now) - $started) / 1sec | math floor)
    $"exit=($status)\nelapsed_seconds=($elapsed)\n" | save -f ($destination | path join 'run.status')
    if $status != 0 { exit $status }
}
