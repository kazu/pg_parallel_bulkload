#!/usr/bin/env nu

def capture [argv: list<string>, log: string] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $"($result.stdout)($result.stderr)" | save -f $log
    $result.exit_code
}

def require [status: int, action: string] {
    if $status != 0 { error make {msg: $"($action) exited with ($status)"} }
}

def main [kind: string, writer: string, warm: string, role: string] {
    let psql = ['psql' '-X' '-v' 'ON_ERROR_STOP=1' '-d' 'postgres']
    let destination = $"/parity-data/integrity/($kind)-($writer)-($warm)"
    let prefix = ($destination | path join $role)
    mkdir $destination
    for suffix in ['-contents.csv' '-vacuum.wal' '-bad.diff' '-dup.diff' '-check.log' '-physical.log'] {
        let path = $"($prefix)($suffix)"
        if ($path | path exists) { rm -f $path }
    }
    for path in (glob $"($prefix)-*.exit") { rm -f $path }
    require (capture ($psql ++ ['-v' $"kind=($kind)" '-f' '/parity/fixtures.sql']) $"($prefix)-setup.log") 'fixtures'
    if $role == 'candidate' and ($destination | path join 'baseline-contents.csv' | path exists) {
        let sql = ("TRUNCATE parity.reference; COPY parity.reference FROM '" + $destination + "/baseline-contents.csv' WITH (FORMAT csv)")
        let result = (run-external psql ...($psql | skip 1) '-c' $sql | complete)
        $"($result.stdout)($result.stderr)" | save --append $"($prefix)-setup.log"
        require $result.exit_code 'reference copy'
        $"baseline(char nl)" | save -f $"($prefix)-oracle"
    } else {
        let result = (run-external psql ...($psql | skip 1) '-c' 'INSERT INTO parity.reference TABLE parity.input_rows' | complete)
        $"($result.stdout)($result.stderr)" | save --append $"($prefix)-setup.log"
        require $result.exit_code 'reference generation'
        ('generated input (baseline comparison unavailable if baseline crashes)' + (char nl)) | save -f $"($prefix)-oracle"
    }
    if $warm == 'warm' {
        let warm_sql = 'SET enable_seqscan=off; SELECT id FROM parity.actual ORDER BY id; SELECT label FROM parity.actual ORDER BY label; SELECT lower(label) FROM parity.actual ORDER BY lower(label); SELECT bucket FROM parity.actual WHERE bucket<5 ORDER BY bucket; SELECT bucket,label FROM parity.actual ORDER BY bucket'
        require (capture ($psql ++ ['-c' $warm_sql]) $"($prefix)-warm.log") 'warmup'
    }
    let source = '/parity-data/input.csv'
    let input = if $role == 'baseline' {$source} else {
        require (capture ['seekzstdsep' 'convert' '--frame-size' '1048576' $source] $"($prefix)-convert.log") 'input conversion'
        $"($source).seek.zst"
    }
    $"INPUT=($input)\nOUTPUT=parity.actual\nTYPE=CSV\nWRITER=($writer)\nCHECK_CONSTRAINTS=YES\nPARSE_ERRORS=INFINITE\nDUPLICATE_ERRORS=INFINITE\nON_DUPLICATE_KEEP=OLD\n" | save -f $"($prefix).ctl"
    require (capture ['nu' '/parity/integrity-measure.nu' 'load' $prefix $role] $"($prefix)-load.measure") 'load measurement'
    let status = (open --raw $"($prefix)-load.exit" | str trim | into int)
    let check = (capture ($psql ++ ['-v' 'target=parity.actual' '-v' 'reference=parity.reference' '-f' '/parity/check.sql']) $"($prefix)-check.log")
    $"($check)(char nl)" | save -f $"($prefix)-check.exit"
    let physical = (capture ($psql ++ ['-v' 'target=parity.actual' '-f' '/parity/physical.sql']) $"($prefix)-physical.log")
    $"($physical)(char nl)" | save -f $"($prefix)-physical.exit"
    if $status != 3 { exit 1 }
    if $role == 'baseline' {
        let sql = ("COPY (SELECT * FROM parity.actual ORDER BY id) TO '" + $prefix + "-contents.csv' WITH (FORMAT csv)")
        require (capture ($psql ++ ['-c' $sql]) $"($prefix)-dump.log") 'baseline dump'
    } else {
        for suffix in ['bad' 'dup'] {
            require (capture ['cmp' $"($destination)/baseline.($suffix)" $"($prefix).($suffix)"] $"($prefix)-($suffix).diff") $"($suffix) comparison"
        }
    }
    require (capture ['nu' '/parity/integrity-measure.nu' 'vacuum' $prefix] $"($prefix)-vacuum.measure") 'vacuum measurement'
    if $check != 0 or $physical != 0 { exit 1 }
}
