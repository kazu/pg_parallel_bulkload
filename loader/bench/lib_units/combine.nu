def main [lib: path, rust: path, output: path,
    --lib-conditions: path, --rust-conditions: path] {
    let lib_rows = (open --raw $lib | from csv --no-infer)
    let rust_rows = (open --raw $rust | from csv --no-infer)
    if ($lib_rows | is-empty) or ($rust_rows | is-empty) {
        error make {msg: 'both variants need measurements'}
    }
    if ($lib_rows | any {|row| $row.variant != 'lib'}) or ($rust_rows | any {|row| $row.variant != 'rust'}) {
        error make {msg: 'variant file contains rows from another implementation'}
    }
    ($lib_rows | append $rust_rows | to csv) | save -f $output
    if ($lib_conditions != null) or ($rust_conditions != null) {
        if ($lib_conditions == null) or ($rust_conditions == null) {
            error make {msg: 'both condition files are required'}
        }
        let lib_meta = (open --raw $lib_conditions | from csv --no-infer)
        let rust_meta = (open --raw $rust_conditions | from csv --no-infer)
        let parsed = ($output | path parse)
        let condition_output = ($parsed.parent | path join $"($parsed.stem)-conditions.csv")
        ($lib_meta | append $rust_meta | to csv) | save -f $condition_output
        print $condition_output
    }
    print $output
}
