def main [lib_csv: path, rust_csv: path, lib_sql_hash: path, rust_sql_hash: path, output: path] {
    let old_hash = (open --raw $lib_sql_hash | str trim)
    let new_hash = (open --raw $rust_sql_hash | str trim)
    if $old_hash == '' or $old_hash != $new_hash {
        error make {msg: 'different writer footprint SQL'}
    }

    let old = (open --raw $lib_csv | from csv)
    let new = (open --raw $rust_csv | from csv)
    let required = [fixture variant rep object_kind object_name oid present bytes]
    for rows in [$old $new] {
        if ($required | any {|column| $column not-in ($rows | columns)}) {
            error make {msg: 'missing writer footprint column'}
        }
        if ((($rows | length) != 21) or
            (($rows | select fixture rep object_kind object_name | uniq | length) != 21)) {
            error make {msg: 'expected seven distinct objects in each of three repetitions'}
        }
        if ((($rows | get fixture | uniq) != [writer_direct]) or
            (($rows | get rep | uniq | sort) != ['1' '2' '3'])) {
            error make {msg: 'incorrect writer footprint fixture or repetitions'}
        }
    }
    if ((($old.variant | uniq) != [lib]) or (($new.variant | uniq) != [rust])) {
        error make {msg: 'incorrect writer footprint variant'}
    }

    let compared = ($old | each {|prior|
        let matches = ($new | where {|row|
            ($row.rep == $prior.rep) and ($row.object_kind == $prior.object_kind) and ($row.object_name == $prior.object_name)})
        if ($matches | length) != 1 {
            error make {msg: $"missing writer object: ($prior.rep)/($prior.object_kind)/($prior.object_name)"}
        }
        let current = ($matches | first)
        let old_bytes = ($prior.bytes | into int)
        let new_bytes = ($current.bytes | into int)
        if ($old_bytes < 0 or $new_bytes < 0) {
            error make {msg: 'negative writer footprint size'}
        }
        {fixture: writer_direct, rep: $prior.rep,
         object_kind: $prior.object_kind, object_name: $prior.object_name,
         lib_oid: $prior.oid, rust_oid: $current.oid,
         lib_present: $prior.present, rust_present: $current.present,
         lib_bytes: $old_bytes, rust_bytes: $new_bytes,
         same: ($prior.present == $current.present and $old_bytes == $new_bytes)}
    } | sort-by rep object_kind object_name)
    $compared | to csv | save -f $output
    let changed = ($compared | where {|row| not $row.same})
    if ($changed | length) > 0 {
        error make {msg: $"writer footprint differs in ($changed | length) objects; see ($output)"}
    }
    print $"verified ($compared | length) writer footprint objects: ($output)"
}
