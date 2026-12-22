#!/usr/bin/env nu
# pg_bulkload's GLOBAL profile for the same CPU budgets, schemas and inputs as scale.nu.
const root = path self ..

def checked [args: list<string>] {
    let result = (^docker ...$args | complete)
    if $result.exit_code != 0 {
        error make { msg: $"docker ($args | str join ' ') exited ($result.exit_code): ($result.stderr)" }
    }
    $result.stdout
}

def global_stages [log: string] {
    let names = [INIT READER WRITER RESET FLUSH MERGE INDEX REINDEX FINI]
    mut global = false
    mut values = {}
    for line in (open --raw $log | lines) {
        if $line =~ '^INFO:  <GLOBAL>' {
            $global = true
            continue
        }
        if $line =~ '^INFO:  <' { $global = false }
        if $global and $line =~ '^INFO:  ' {
            let fields = ($line | parse -r '^INFO:\s+(?<stage>[A-Z]+)\s*:\s*(?<seconds>\d+(?:\.\d+)?)\s')
            if ($fields | is-empty) { error make { msg: $"invalid GLOBAL profile line: ($line)" } }
            let stage = ($fields | get stage.0)
            let seconds = ($fields | get seconds.0)
            if $stage not-in $names { error make { msg: $"unknown GLOBAL stage: ($stage)" } }
            if $stage in ($values | columns) { error make { msg: $"duplicate GLOBAL stage: ($stage)" } }
            if ($seconds | into float) < 0 { error make { msg: $"negative GLOBAL stage: ($stage)" } }
            $values = ($values | insert $stage $seconds)
        }
    }
    let saved = $values
    $names | each {|stage|
        if $stage not-in ($saved | columns) { error make { msg: $"missing GLOBAL stage: ($stage)" } }
        $saved | get $stage
    }
}

def main [] {
    ulimit -v 4194304
    cd $root
    let compose = ['compose' '-p' ($env.PARITY_PROJECT? | default 'ppbl-t1-profile') '-f' 'docker/bench/compose.yaml' '-f' 'docker/parity/scale-compose.yaml']
    let destination = $"($env.PARITY_RESULTS? | default 'tmp/t4-results')/bench/pgb-stages-(date now | date to-timezone UTC | format date '%Y%m%dT%H%M%SZ')"
    mkdir $destination
    ('cores,kind,repeat,INIT,READER,WRITER,RESET,FLUSH,MERGE,INDEX,REINDEX,FINI' + (char nl)) | save --raw --force $"($destination)/stages.csv"
    let cores_list = (($env.PGB_STAGES_CORES? | default '1 2 4 8 16') | str trim | split row -r '\s+')
    let kinds = (($env.PGB_STAGES_KINDS? | default 'narrow toast indexes') | str trim | split row -r '\s+')

    with-env {PROFILE: '1', WAL_LEVEL: 'minimal'} {
        for cores in $cores_list {
            with-env {BENCH_CPUS: $cores} {
                checked ($compose | append ['up' '-d' '--wait' '--force-recreate' 'db']) | ignore
                checked ($compose | append ['exec' '-T' 'db' 'chown' 'postgres:postgres' '/bench-data']) | ignore
                checked ($compose | append ['exec' '-T' '-u' 'postgres' '-e' $"INPUT_BYTES=($env.BENCH_INPUT_BYTES? | default '16777216')" 'db' 'nu' '/bench/prepare.nu']) | ignore
                for repeat in 1..3 {
                    for kind in $kinds {
                        let input = (if $kind == 'toast' { '/bench-data/toast-input.data' } else { '/bench-data/csv-input.data' })
                        let log = $"($destination)/($cores)-($kind)-($repeat).log"
                        checked ($compose | append ['exec' '-T' '-u' 'postgres' 'db' 'psql' '-X' '-q' '-v' 'ON_ERROR_STOP=1' '-d' 'postgres' '-v' $"kind=($kind)" '-f' '/bench/schema.sql']) | ignore
                        checked ($compose | append ['exec' '-T' '-u' 'postgres' 'db' 'psql' '-X' '-q' '-c' 'CHECKPOINT']) | ignore
                        checked ($compose | append ['exec' '-T' '-u' 'postgres' 'db' '/bench-data/generate' 'evict' $input]) | ignore
                        let sql = ("SELECT * FROM pgbulkload.pg_bulkload(ARRAY['INPUT=" + $input + "', 'OUTPUT=bench.packed', 'WRITER=DIRECT', 'TYPE=CSV'])")
                        ^docker ...$compose exec -T -u postgres db psql -X -v ON_ERROR_STOP=1 -d postgres -c $sql o+e> $log
                        let status = $env.LAST_EXIT_CODE
                        if $status != 0 { error make { msg: $"($log): pg_bulkload exited ($status)" } }
                        let values = (global_stages $log)
                        $"([$cores $kind ($repeat | into string)] | append $values | str join ',')\n" | save --raw --append $"($destination)/stages.csv"
                    }
                }
            }
        }
        checked ($compose | append ['stop' '-t' '3' 'db']) | ignore
    }
    print $destination
}
