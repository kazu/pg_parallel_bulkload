#!/usr/bin/env nu

def --wrapped main [...args: string] {
    let candidate = ($env.PARITY_LOADER? | default '/usr/lib/postgresql/18/bin/pg_bulkload')
    let prefix = (if ($env.PARITY_WORKERS_FLAG? | default '') != '' {[$env.PARITY_WORKERS_FLAG $env.PARITY_WORKERS]} else {[]})
    let command = (if $candidate in ['/parity/ppbl-loader.sh' '/parity/ppbl-loader.nu'] { [nu /parity/ppbl-loader.nu] } else {[$candidate]})
    let argv = ($command | append $prefix | append $args)
    let result = (do { run-external ($argv | first) ...($argv | skip 1) } | complete)
    if $result.stdout != '' { print -n $result.stdout }
    if $result.stderr != '' { print -e -n $result.stderr }
    exit $result.exit_code
}
