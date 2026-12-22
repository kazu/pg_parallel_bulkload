use std/assert
const runner = path self input-path-run.nu
const case_script = path self input-path-case.nu

def main [] {
    let fixture = ($"tmp/input-path-run-test-(random uuid)" | path expand)
    let stubs = ($fixture | path join bin)
    let output = ($fixture | path join output)
    mkdir $stubs
    let fake_docker = r#'#!/bin/sh
if [ "$1" = inspect ]; then exit 1; fi
if [ "$1" = image ]; then printf '[]\n'; exit 0; fi
for arg do
    case "$arg" in
        timeout) exit 124 ;;
        --version) printf 'postgres (PostgreSQL) 19.0\n'; exit 0 ;;
        sha256sum) printf 'abc  /bench-data/csv-input.data\n'; exit 0 ;;
        cat) printf 'rows=4 bytes=32 seed=20261016\n'; exit 0 ;;
        logs) printf 'stub database log\n'; exit 0 ;;
    esac
done
'#
    $fake_docker | save -f ($stubs | path join docker)
    ^chmod +x ($stubs | path join docker)
    for variant in [old new] {
        let source = ($fixture | path join $variant)
        mkdir ($source | path join bench)
        'stub source' | save -f ($source | path join input-path-source.sha256)
        let generator = if $variant == new { 'four-column generator' } else { 'old generator' }
        $generator | save -f ($source | path join bench generate.c)
    }
    $env.PATH = ($env.PATH | prepend $stubs)
    $env.BENCH_ROOT = $output
    $env.BENCH_SIZES = '32'
    $env.BENCH_WORKERS = '1'
    $env.BENCH_OLD_SOURCE = ($fixture | path join old)
    $env.BENCH_NEW_SOURCE = ($fixture | path join new)
    let result = (^nu $runner | complete)
    assert equal $result.exit_code 124 $result.stderr
    assert equal (open --raw ($output | path join exit) | str trim) '124'
    assert equal (open --raw ($output | path join config.txt) | lines | length) 7
    assert equal (open --raw ($output | path join events.log) | lines | length) 1
    assert (($output | path join input-32.txt) | path exists)
    assert (($output | path join options-32-old-1-verify.txt) | path exists)
    assert (($output | path join resource-32-old-1-verify.txt) | path exists)
    assert (($output | path join last-db.log) | path exists)
    assert equal (open --raw ($output | path join generate.c)) 'four-column generator'
    r#'#!/bin/sh
exit 7
'# | save -f ($stubs | path join psql)
    ^chmod +x ($stubs | path join psql)
    let case_result = (^nu $case_script 1 false true ($fixture | path join case) | complete)
    assert equal $case_result.exit_code 7 $case_result.stderr
    assert equal (open --raw ($fixture | path join case exit) | str trim) '7'
    rm -r $fixture
    print 'input path runner: source generator provenance, timeout and case exit passed'
}
