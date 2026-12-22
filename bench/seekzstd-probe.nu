#!/usr/bin/env nu
# Text probes preserved beside each seekzstd run.
def main [mode: string] {
    if $mode not-in [input resource] { error make {msg: 'mode must be input or resource'} }
    if $mode == 'input' {
        print (^sha256sum /bench-data/csv-input.data /bench-data/csv-input.seek.zst)
        if $env.LAST_EXIT_CODE != 0 { error make {msg: 'input sha256sum failed'} }
        print (open --raw /bench-data/csv-input.meta)
        print (open --raw /bench-data/csv-input.convert.meta)
        print (^postgres --version)
        if $env.LAST_EXIT_CODE != 0 { error make {msg: 'postgres --version failed'} }
    }
    for name in [cpu.max memory.max memory.swap.max] {
        print (open --raw ($'/sys/fs/cgroup/($name)'))
    }
    let libraries = (glob '/usr/lib/postgresql/*/lib/ppbl.so')
    if ($libraries | is-empty) { error make {msg: 'ppbl.so not found'} }
    ^sha256sum ...$libraries
    if $env.LAST_EXIT_CODE != 0 { error make {msg: 'ppbl.so sha256sum failed'} }
}
