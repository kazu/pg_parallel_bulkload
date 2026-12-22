#!/usr/bin/env nu

def swap [action: string, dbname: string, log: string] {
    let result = (do { ^psql -X -q -v ON_ERROR_STOP=1 -d $dbname -f $"/parity/ppbl-($action).sql" } | complete)
    $"($result.stdout)($result.stderr)" | save --append $log
    if $result.exit_code != 0 { error make {msg: $"could not ($action) pgbulkload.pg_bulkload in ($dbname) (see ($log))"} }
}

def --wrapped main [...args: string] {
    mut dbname = ($env.PGDATABASE? | default 'postgres')
    for entry in ($args | enumerate) {
        if $entry.item == '-d' { $dbname = ($args | get ($entry.index + 1)) }
        if ($entry.item | str starts-with '--dbname=') { $dbname = ($entry.item | str replace '--dbname=' '') }
    }
    mut argv = $args
    if ($env.PARITY_WORKERS? | default '') != '' and ($env.PARITY_WORKERS_FLAG? | default '') == '' {
        $argv = ($argv | append [-o $"PARALLEL_WORKERS=($env.PARITY_WORKERS)"])
    }
    for option in ($env.PARITY_LOADER_OPTS? | default '' | split row -r '\s+' | where $it != '') {
        $argv = ($argv | append [-o $option])
    }
    let log = ($env.PPBL_SWAP_LOG? | default '/tmp/ppbl-swap.log')
    let prepared = (($env.PPBL_LIBRARY_PREPARED? | default '') != '')
    if not $prepared { swap swap $dbname $log }
    let command_args = $argv
    let result = (do { ^/usr/lib/postgresql/18/bin/pg_bulkload ...$command_args } | complete)
    if $result.stdout != '' { print -n $result.stdout }
    if $result.stderr != '' { print -e -n $result.stderr }
    if not $prepared { swap restore $dbname $log }
    exit $result.exit_code
}
