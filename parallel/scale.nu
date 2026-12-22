#!/usr/bin/env nu
# Run the common CPU-budget suite with ppbl as the candidate.
const root = path self ..

def main [--worker] {
    ulimit -v 4194304
    cd $root
    let compose = ($env.PARITY_COMPOSE? | default 'docker/parallel/compose.yaml')
    let project = ($env.PARITY_PROJECT? | default 'ppbl-t4')
    with-env {
        PARITY_PROJECT: $project
        PARITY_COMPOSE: $compose
        PARITY_RESULTS: 'tmp/t4-results'
        PARITY_LOADER: '/parity/ppbl-loader.sh'
        PARITY_PREPARE_LOADER: '/parity/ppbl-prepare.sh'
    } {
        let args = (if $worker { ['--worker'] } else { [] })
        ^nu bench/scale.nu ...$args
        if $env.LAST_EXIT_CODE != 0 {
            error make { msg: $"bench/scale.nu exited ($env.LAST_EXIT_CODE)" }
        }
    }
}
