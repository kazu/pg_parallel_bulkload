#!/usr/bin/env nu
# Generate the seekzstd comparison input. Time both generation and conversion.
def checked [label: string, status: int] {
    if $status != 0 { error make {msg: $"($label) failed with exit status ($status)"} }
}

def main [] {
    let bytes = ($env.INPUT_BYTES? | default '268435456' | into int)
    let path = '/bench-data/csv-input'
    let data = $"($path).data"
    let compressed = $"($path).seek.zst"
    let ready = $"($path).ready"
    let meta = $"($path).meta"
    let generator_hash = (^sha256sum /bench/generate.c | str trim)
    checked 'sha256sum' $env.LAST_EXIT_CODE
    let fingerprint = $"($generator_hash):($bytes):1:csv:seek.zst"

    ^cc -std=c11 -O2 -Wall -Wextra -Werror /bench/generate.c -o /bench-data/generate
    checked 'cc' $env.LAST_EXIT_CODE

    if (($data | path exists) and ($compressed | path exists) and ($ready | path exists)
        and ($meta | path exists) and ($"($path).convert.meta" | path exists)
        and ((ls $data | get 0.size) > 0B) and ((ls $compressed | get 0.size) > 0B)
        and ((ls $meta | get 0.size) > 0B)
        and ((open --raw $meta | lines | first | str starts-with 'rows='))
        and ((open --raw $ready | str trim) == $fingerprint)) {
        $"($bytes)\n" | save -f /bench-data/input.bytes
        return
    }

    if ($ready | path exists) { rm $ready }
    let generated = (try {
        ^/usr/bin/time -v /bench-data/generate csv ($bytes | into string) 1 o> $data e> $meta
        0
    } catch {|failure| $failure.exit_code? | default 1 })
    checked 'generate' $generated
    ^/usr/bin/time -v -o $"($path).convert.meta" seekzstdsep convert --frame-size 1048576 $data $compressed
    checked 'seekzstdsep convert' $env.LAST_EXIT_CODE

    $"($fingerprint)\n" | save -f $ready
    $"($bytes)\n" | save -f /bench-data/input.bytes
}
