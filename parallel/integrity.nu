#!/usr/bin/env nu

def main [] {
    $env.PARITY_PROJECT = ($env.PARITY_PROJECT? | default 'ppbl-t4')
    $env.PARITY_COMPOSE = ($env.PARITY_COMPOSE? | default 'docker/parallel/compose.yaml')
    $env.PARITY_RESULTS = ($env.PARITY_RESULTS? | default 'tmp/t4-results')
    $env.PARITY_LOADER = ($env.PARITY_LOADER? | default '/parity/ppbl-loader.nu')
    $env.PARITY_PREPARE_LOADER = ($env.PARITY_PREPARE_LOADER? | default '/parity/ppbl-prepare.sh')
    let compose = ['docker' 'compose' '-p' $env.PARITY_PROJECT '-f' $env.PARITY_COMPOSE]
    let argv = ($compose ++ ['up' '-d' '--wait' 'db'])
    let up = (run-external ($argv | first) ...($argv | skip 1) | complete)
    if $up.exit_code != 0 { error make {msg: $up.stderr} }
    let result = (^nu parity/integrity-run.nu | complete)
    print $result.stdout
    if $result.stderr != '' { print --stderr $result.stderr }
    if $result.exit_code != 0 { exit $result.exit_code }
}
