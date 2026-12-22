def main [] {
    let root = (^mktemp -d -t ppbl-footprint-XXXXXX | str trim)
    let lib_csv = ($root | path join lib.csv)
    let rust_csv = ($root | path join rust.csv)
    let lib_hash = ($root | path join lib.sha256)
    let rust_hash = ($root | path join rust.sha256)
    let output = ($root | path join diff.csv)
    let compare = ($env.PWD | path join compare-footprint.nu)
    let fixtures = [function_direct function_toast function_empty function_error]
    let lib = ($fixtures | each {|fixture|
        [1 2 3] | each {|rep|
            {fixture: $fixture, variant: lib, rep: $rep,
             heap_bytes: 8192, index_bytes: 8192, toast_bytes: 0, lsf_bytes: 0}
        }
    } | flatten)
    let rust = ($lib | each {|row| $row | update variant rust})
    $lib | to csv | save $lib_csv
    $rust | to csv | save $rust_csv
    'fixture-hash' | save $lib_hash
    'fixture-hash' | save $rust_hash
    let equal = (^nu $compare $lib_csv $rust_csv $lib_hash $rust_hash $output | complete)
    if $equal.exit_code != 0 {
        error make {msg: $"equal physical sizes were rejected: ($equal.stderr)"}
    }
    if ((open --raw $output | from csv | length) != 12) {
        error make {msg: 'missing physical-size rows'}
    }

    let changed = ($rust | enumerate | each {|item|
        if $item.index == 0 { $item.item | update heap_bytes 16384 } else { $item.item }
    })
    $changed | to csv | save -f $rust_csv
    let mismatch = (^nu $compare $lib_csv $rust_csv $lib_hash $rust_hash $output | complete)
    if $mismatch.exit_code == 0 {
        error make {msg: 'different physical size was accepted'}
    }
    if ((open --raw $output | from csv --no-infer | where same == 'false' | length) != 1) {
        error make {msg: 'physical-size difference was not recorded'}
    }

    'different-hash' | save -f $rust_hash
    let source_mismatch = (^nu $compare $lib_csv $rust_csv $lib_hash $rust_hash $output | complete)
    if $source_mismatch.exit_code == 0 {
        error make {msg: 'different footprint SQL was accepted'}
    }
    print 'physical-footprint comparison checks passed'
}
