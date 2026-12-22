def main [lib_csv: path, rust_csv: path, lib_sql_hash: path, rust_sql_hash: path, output: path] {
    let lib_hash = (open --raw $lib_sql_hash | str trim)
    let rust_hash = (open --raw $rust_sql_hash | str trim)
    if $lib_hash == '' or $lib_hash != $rust_hash {
        error make {msg: 'different physical-footprint SQL'}
    }

    let lib = (open --raw $lib_csv | from csv --no-infer)
    let rust = (open --raw $rust_csv | from csv --no-infer)
    let required = [fixture variant rep heap_bytes index_bytes toast_bytes lsf_bytes]
    for rows in [$lib $rust] {
        if ($required | any {|column| $column not-in ($rows | columns)}) {
            error make {msg: 'missing physical-footprint column'}
        }
        if ($rows | length) != 12 or (($rows | select fixture rep | uniq | length) != 12) {
            error make {msg: 'expected four fixtures and three distinct repetitions'}
        }
        for fixture in [function_direct function_toast function_empty function_error] {
            if (($rows | where fixture == $fixture | get rep | sort) != ['1' '2' '3']) {
                error make {msg: $"missing physical-footprint repetition: ($fixture)"}
            }
        }
    }
    if (($lib.variant | uniq) != [lib]) or (($rust.variant | uniq) != [rust]) {
        error make {msg: 'incorrect physical-footprint variant'}
    }

    let compared = ($lib | each {|old|
        let current = ($rust | where fixture == $old.fixture and rep == $old.rep | first)
        let old_bytes = ($old | select heap_bytes index_bytes toast_bytes lsf_bytes)
        let rust_bytes = ($current | select heap_bytes index_bytes toast_bytes lsf_bytes)
        for field in [heap_bytes index_bytes toast_bytes lsf_bytes] {
            if (($old | get $field | into int) < 0) or (($current | get $field | into int) < 0) {
                error make {msg: $"negative physical size: ($old.fixture)/($field)"}
            }
        }
        {fixture: $old.fixture, rep: $old.rep,
         lib_heap_bytes: $old.heap_bytes, rust_heap_bytes: $current.heap_bytes,
         lib_index_bytes: $old.index_bytes, rust_index_bytes: $current.index_bytes,
         lib_toast_bytes: $old.toast_bytes, rust_toast_bytes: $current.toast_bytes,
         lib_lsf_bytes: $old.lsf_bytes, rust_lsf_bytes: $current.lsf_bytes,
         same: ($old_bytes == $rust_bytes)}
    } | sort-by fixture rep)
    $compared | to csv | save -f $output
    let changed = ($compared | where {|row| not $row.same})
    if ($changed | length) != 0 {
        error make {msg: $"physical footprint differs in ($changed | length) fixture/repetitions; see ($output)"}
    }
    print $"verified ($compared | length) matching physical-footprint rows: ($output)"
}
