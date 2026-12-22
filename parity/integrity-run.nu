#!/usr/bin/env nu

def execute [argv: list<string>] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    if $result.exit_code != 0 { error make {msg: $result.stderr} }
    $result.stdout
}

def capture [argv: list<string>, log: string] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $"($result.stdout)($result.stderr)" | save -f $log
    $result
}

def main [] {
    let project = ($env.PARITY_PROJECT? | default 'ppbl-t2')
    let compose_file = ($env.PARITY_COMPOSE? | default 'docker/parity/compose.yaml')
    let destination = ($env.PARITY_RESULTS? | default 'tmp/t2-results') | path join 'integrity'
    let prepare = ($env.PARITY_PREPARE_LOADER? | default '')
    let compose = ['docker' 'compose' '-p' $project '-f' $compose_file]
    mkdir $destination
    mut rows = []
    mut failed = 0
    for kind in ['ordinary' 'include'] {
        for writer in ['DIRECT' 'BUFFERED'] {
            for warm in ['cold' 'warm'] {
                for role in ['baseline' 'candidate'] {
                    let name = $"($kind)-($writer)-($warm)-($role)"
                    if $prepare != '' {
                        execute ($compose ++ ['exec' '-T' '-u' 'postgres' 'db' $prepare $role]) | ignore
                    }
                    let started = (date now | format date '%Y-%m-%dT%H:%M:%S%:z')
                    let prepared = if $prepare == '' {''} else {'1'}
                    let run = (capture ($compose ++ [
                        'exec' '-T' '-u' 'postgres' '-e' 'PARITY_LOADER'
                        '-e' $"PPBL_LIBRARY_PREPARED=($prepared)" 'db' 'timeout' '45s'
                        'nu' '/parity/integrity-case.nu' $kind $writer $warm $role
                    ]) ($destination | path join $"($name)-run.log"))
                    mut container = (execute ($compose ++ ['ps' '-aq' 'db']) | str trim)
                    let running = (execute ['docker' 'inspect' '-f' '{{.State.Running}}' $container] | str trim)
                    if $running == 'false' {
                        capture ['docker' 'logs' '--since' $started $container] ($destination | path join $"($name)-server.log") | ignore
                        capture ['bash' 'parity/restart.sh'] ($destination | path join $"($name)-restart.log") | ignore
                        $container = (execute ($compose ++ ['ps' '-aq' 'db']) | str trim)
                    }
                    let case_dir = ($destination | path join $"($kind)-($writer)-($warm)")
                    mkdir $case_dir
                    execute ['docker' 'cp' $"($container):/parity-data/integrity/($kind)-($writer)-($warm)/." $"($case_dir)/"] | ignore
                    let classification = (capture [
                        'nu' 'parity/classify-integrity.nu' $kind $writer $warm $role
                        ($run.exit_code | into string)
                    ] ($destination | path join $"($name)-classify.log"))
                    if $classification.exit_code != 0 { $failed += 1 }
                    $rows = ($rows | append {
                        kind: $kind, writer: $writer, warm: $warm, role: $role,
                        exit: $run.exit_code, classification: ($classification.stdout | str trim)
                    })
                    $rows | to csv | save -f ($destination | path join 'results.csv')
                }
            }
        }
    }
    if $failed != 0 { exit 1 }
}
