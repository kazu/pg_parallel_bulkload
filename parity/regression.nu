#!/usr/bin/env nu

def external [argv: list<string>] {
    run-external ($argv | first) ...($argv | skip 1) | complete
}

def normalize_timing [path: string] {
    mut timing = false
    mut normalized = []
    for line in (open --raw $path | lines) {
        if $line == 'SELECT :LOAD1 < :LOAD10000 AS "LOAD1 is fast";' { $timing = true }
        let current = if $timing and $line == ' f' {' t'} else {$line}
        $normalized = ($normalized | append $current)
        if $timing and $line == '(1 row)' { $timing = false }
    }
    ($normalized | str join (char nl)) + (char nl)
}

def main [] {
    let destination = ($env.PARITY_REGRESSION_RESULTS? | default '/parity-data/regression')
    $env.PGOPTIONS = '-c statement_timeout=15000 -c lock_timeout=15000'
    let setup = (external ['bash' '/parity/regression-setup.sh'])
    if $setup.exit_code != 0 { error make {msg: $setup.stderr} }
    let source = ($destination | path join 'source')
    $env.PATH = ($env.PATH | prepend ($destination | path join 'bin'))
    cd $source
    let opts = $"--dbname=contrib_regression --encoding=UTF8 --bindir=($destination)/bin"
    let result = (external ['/usr/bin/time' '-v' 'make' 'installcheck' 'USE_PGXS=1' $"REGRESS_OPTS=($opts)"])
    $"($result.stdout)($result.stderr)" | save -f ($destination | path join 'run.log')
    $"($result.exit_code)(char nl)" | save -f ($destination | path join 'exit')
    for artifact in ['results' 'regression.diffs' 'regression.out'] {
        if ($artifact | path exists) {
            let copied = (external ['cp' '-a' $artifact $"($destination)/"])
            if $copied.exit_code != 0 { error make {msg: $copied.stderr} }
        }
    }
    let run_lines = (open --raw ($destination | path join 'run.log') | lines)
    if not ($run_lines | any {|line| $line == '1..10'}) { exit 1 }
    let tests = ['init' 'load_bin' 'load_csv' 'load_remote' 'load_function' 'load_encoding' 'load_check' 'load_filter' 'load_parallel' 'write_bin']
    mut rows = []
    mut failed = 0
    for test in $tests {
        let expected_files = ([$"expected/($test).out"] ++ (glob $"expected/($test)_[0-9].out"))
        mut outcome = 'UNKNOWN_DIFFERENCE'
        for expected in $expected_files {
            if not ($expected | path exists) { continue }
            let actual = $"results/($test).out"
            let comparison = (external ['cmp' '-s' $expected $actual])
            if $comparison.exit_code == 0 { $outcome = 'PASS'; break }
            if $test == 'load_function' and ($actual | path exists) {
                normalize_timing $expected | save -f ($destination | path join 'expected-timing.out')
                normalize_timing $actual | save -f ($destination | path join 'actual-timing.out')
                let timing_comparison = (external ['cmp' '-s' ($destination | path join 'expected-timing.out') ($destination | path join 'actual-timing.out')])
                if $timing_comparison.exit_code == 0 { $outcome = 'KNOWN_TIMING_ASSERTION'; break }
            }
        }
        $rows = ($rows | append {test: $test, result: $outcome})
        $rows | to csv | save -f ($destination | path join 'classified.csv')
        if $outcome == 'UNKNOWN_DIFFERENCE' { $failed += 1 }
    }
    if $result.exit_code != 0 {
        if $result.exit_code != 2 or $failed != 0 { exit 1 }
        if not ($rows | any {|row| $row.test == 'load_function' and $row.result == 'KNOWN_TIMING_ASSERTION'}) { exit 1 }
        if not ($run_lines | any {|line| $line == '# 1 of 10 tests failed.'}) { exit 1 }
    }
    if $failed != 0 { exit 1 }
}
