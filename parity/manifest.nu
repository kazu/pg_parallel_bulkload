#!/usr/bin/env nu

def output [argv: list<string>] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    if $result.exit_code != 0 { error make {msg: $result.stderr} }
    $result.stdout
}

def main [] {
    let files = ((glob '/parity/*.sh' | sort) ++ (glob '/parity/*.nu' | sort) ++
        (glob '/parity/*.sql' | sort) ++ (glob '/parity/*.awk' | sort) ++
        ['/parity/allowlist.tsv'])
    let parts = [
        (output ['uname' '-a'])
        (output ['postgres' '--version'])
        (output ['pg_bulkload' '--version'])
        (open --raw /sys/fs/cgroup/cpu.max)
        (open --raw /sys/fs/cgroup/memory.max)
        (output (['sha256sum'] ++ $files))
    ]
    $parts | str join '' | save -f /parity-data/manifest.txt
}
