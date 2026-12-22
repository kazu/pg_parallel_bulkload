def main [] {
    let root = (^mktemp -d -t ppbl-unit-compare-XXXXXX | str trim)
    let csv = ($root | path join runs.csv)
    let good = "fixture,stage,variant,rep,seconds,cpu_seconds,status,output_hex\nquoted_csv,parse,lib,1,2,3,ok,612c62\nquoted_csv,parse,rust,1,1,2,ok,612c62\nquoted_csv,parse,lib,2,2,3,ok,612c62\nquoted_csv,parse,rust,2,1,2,ok,612c62\nquoted_csv,parse,lib,3,2,3,ok,612c62\nquoted_csv,parse,rust,3,1,2,ok,612c62\n"
    $good | save $csv
    let local = ($env.PWD | path join compare.nu)
    let compare = (if ($local | path exists) { $local } else {
        $env.PWD | path join loader/bench/lib_units/compare.nu
    })
    let good_run = (^nu $compare $csv | complete)
    if $good_run.exit_code != 0 { error make {msg: $"equal results were rejected: ($good_run.stderr)"} }
    let rows = (open --raw ($root | path join runs-summary.csv) | from csv)
    if ($rows | length) != 2 { error make {msg: 'missing summary rows'} }
    if (($rows | where variant == rust | first).seconds_median | into float) != 1 {
        error make {msg: 'wrong median'}
    }
    let performance = (open --raw ($root | path join runs-performance.csv) | from csv)
    if ($performance | length) != 1 or (($performance | first).speedup_median | into float) != 2 {
        error make {msg: 'wrong paired speedup'}
    }
    let conditions = ($root | path join conditions.csv)
    let header = 'case_name,variant,rep,product_version,source_sha256,probe_sha256,setup_sha256,run_sha256,check_sha256,pg_server_version,pgrx_version,cpu_method,image_id'
    let metadata = ([1 2 3] | each {|rep|
        [$"quoted_csv,lib,($rep),0.8.0,oldsource,probe,setup,run,check,18.6,0.19.5,cgroup,oldimage"
         $"quoted_csv,rust,($rep),0.9.0,newsource,probe,setup,run,check,18.6,0.19.5,cgroup,newimage"]
    } | flatten | prepend $header | str join (char nl))
    $metadata | save $conditions
    let conditions_run = (^nu $compare $csv --conditions $conditions | complete)
    if $conditions_run.exit_code != 0 { error make {msg: 'equal conditions were rejected'} }
    let verified_performance = (open --raw ($root | path join runs-performance.csv) | from csv)
    if ($verified_performance | first).quality != 'consistent_3_runs' {
        error make {msg: 'verified speedup was not classified'}
    }
    ($metadata | str replace 'run,check,18.6,0.19.5,cgroup,newimage'
        'changed,check,18.6,0.19.5,cgroup,newimage') | save -f $conditions
    let changed_conditions_run = (^nu $compare $csv --conditions $conditions | complete)
    if $changed_conditions_run.exit_code == 0 {
        error make {msg: 'different SQL fixture was accepted'}
    }
    let baseline = ($good | lines | where {|line| not ($line | str contains ',rust,')} | str join (char nl))
    let reference = ($root | path join reference.csv)
    $baseline | save $reference
    let reference_run = (^nu $compare $csv --reference $reference | complete)
    if $reference_run.exit_code != 0 { error make {msg: 'matching reference was rejected'} }
    ($baseline | str replace 'ok,612c62' 'ok,612c63') | save -f $reference
    let changed_reference_run = (^nu $compare $csv --reference $reference | complete)
    if $changed_reference_run.exit_code == 0 {
        error make {msg: 'changed frozen oracle was accepted'}
    }
    $baseline | save -f $csv
    let base_run = (^nu $compare $csv --baseline-only | complete)
    if $base_run.exit_code != 0 { error make {msg: 'baseline was rejected'} }
    let missing_run = (^nu $compare $csv | complete)
    if $missing_run.exit_code == 0 { error make {msg: 'missing variant was accepted'} }
    ($good | str replace 'rust,3,1,2,ok,612c62' 'rust,3,1,2,ok,612c63') | save -f $csv
    let bad_run = (^nu $compare $csv | complete)
    if $bad_run.exit_code == 0 { error make {msg: 'different bytes were accepted'} }
    ($good + 'quoted_csv,parse,lib,1,2,3,ok,612c62' + (char nl)) | save -f $csv
    let duplicate_run = (^nu $compare $csv | complete)
    if $duplicate_run.exit_code == 0 { error make {msg: 'duplicate run was accepted'} }
    ($good | str replace 'lib,3,2,3,ok,612c62' 'lib,4,2,3,ok,612c62') | save -f $csv
    let wrong_rep_run = (^nu $compare $csv | complete)
    if $wrong_rep_run.exit_code == 0 { error make {msg: 'wrong repeat number was accepted'} }
    let writer_good = "fixture,stage,variant,rep,seconds,cpu_seconds,status,output_hex,backend_cpu_seconds\nwriter,insert,lib,1,2,1.5,ok,30,1\nwriter,insert,rust,1,1,0.75,ok,30,0.5\nwriter,insert,lib,2,2,1.5,ok,30,1\nwriter,insert,rust,2,1,0.75,ok,30,0.5\nwriter,insert,lib,3,2,1.5,ok,30,1\nwriter,insert,rust,3,1,0.75,ok,30,0.5\n"
    $writer_good | save -f $csv
    let writer_run = (^nu $compare $csv | complete)
    if $writer_run.exit_code != 0 { error make {msg: 'writer CPU columns were rejected'} }
    let writer_performance = (open --raw ($root | path join runs-performance.csv) | from csv)
    if (($writer_performance | first).backend_cpu_speedup_median | into float) != 2 {
        error make {msg: 'wrong backend CPU speedup'}
    }
    rm -r $root
    print 'comparison checks passed'
}
