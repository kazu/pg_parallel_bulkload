#!/usr/bin/env nu

def checked [command: list<string>] {
    let result = (do { run-external ($command | first) ...($command | skip 1) } | complete)
    if $result.exit_code != 0 { error make {msg: $"($command | str join ' ') failed: ($result.stderr)"} }
    $result.stdout
}

def main [] {
    let bytes = ($env.INPUT_BYTES? | default '268435456')
    checked [cc -std=c11 -O2 -Wall -Wextra -Werror /bench/generate.c -o /bench-data/generate] | ignore
    let generator_hash = (checked [sha256sum /bench/generate.c] | str trim)
    for kind in [csv toast duplicate fixed tbl sample] {
        let path = $"/bench-data/($kind)-input"
        let ready = $"($path).ready"
        let data = $"($path).data"
        let meta = $"($path).meta"
        let twin = (if $kind == tbl {$"($path).tbl.seek.zst"} else {$"($path).seek.zst"})
        let fingerprint = $"($generator_hash):($bytes):1:($kind):seek.zst"
        if ($data | path exists) and ($twin | path exists) and ($ready | path exists) and ($meta | path exists) {
            let size = (ls $data | get size | first)
            let compressed = (ls $twin | get size | first)
            let has_timing = (open --raw $meta | str contains 'Maximum resident set size')
            if $size > 0B and $compressed > 0B and $has_timing and (open --raw $ready | str trim) == $fingerprint { continue }
        }
        rm -f $ready
        let status = (try { ^/usr/bin/time -v /bench-data/generate $kind $bytes 1 o> $data e> $meta; 0 } catch {|failure| $failure.exit_code? | default 1 })
        if $status != 0 { error make {msg: $"input generation failed for ($kind): exit ($status)"} }
        let options = (if $kind == fixed {['--finder' 'fixed' '--finder-arg' '921']} else if $kind == tbl {['--separator' $"|(char nl)"]} else {[]})
        checked ([seekzstdsep convert --frame-size '1048576'] | append $options | append [$data $twin]) | ignore
        $"($fingerprint)\n" | save -f $ready
    }
    $"($bytes)\n" | save -f /bench-data/input.bytes
}
