#!/usr/bin/env nu

def checked [command: list<string>] {
    let result = (do { run-external ($command | first) ...($command | skip 1) } | complete)
    if $result.exit_code != 0 { error make {msg: $"($command | str join ' ') failed: ($result.stderr)"} }
    $result.stdout
}

def main [mode: string] {
    if $mode not-in [compact scale] { error make {msg: 'expected compact or scale'} }
    let suite = ($env.BENCH_SUITE? | default '')
    if $suite == '' { error make {msg: 'BENCH_SUITE is required'} }
    let destination = $"/bench-data/results/($suite)"
    mkdir $destination
    let shell_files = (glob '/bench/*.sh' | sort)
    let nu_files = (glob '/bench/*.nu' | sort)
    let sql_files = (glob '/bench/*.sql' | sort)
    let old_parity = (if $mode == scale and ('/parity/loader.sh' | path exists) {['/parity/loader.sh']} else {[]})
    let new_parity = (if $mode == scale and ('/parity/loader.nu' | path exists) {['/parity/loader.nu']} else {[]})
    let files = ($shell_files | append $sql_files | append ['/bench/generate.c'] | append $old_parity | append $nu_files | append $new_parity)
    let hashes = (checked ([sha256sum] | append $files))
    if $mode == compact { $hashes | save -f $"($destination)/manifest.sha256"; return }
    let header = ([
        (checked [uname -a] | str trim)
        (checked [postgres --version] | str trim)
        (checked [pg_bulkload --version] | str trim)
        (open --raw /sys/fs/cgroup/memory.max | str trim)
    ] | str join (char nl))
    $"($header)\n($hashes)" | save -f $"($destination)/manifest.txt"
}
