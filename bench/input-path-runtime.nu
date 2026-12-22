# Add the pinned benchmark-only Nushell target to older source snapshots.
export def allow-pg18-lint [] {
    let dockerfile = $in
    let lint = '--features ppbl/pg18,ppbl/probe -- -D warnings'
    if ($dockerfile | str contains $lint) {
        $dockerfile | str replace $lint $"($lint) -A clippy::field_reassign_with_default"
    } else {
        $dockerfile
    }
}

export def append-bench-nu-target [] {
    let dockerfile = $in
    if ($dockerfile | str contains 'FROM final AS bench_nu') { return $dockerfile }
    let reference = (open --raw docker/parallel/Dockerfile)
    let download = ($reference | split row 'FROM builder_system AS bench_nu_download' | get 1 | split row --regex '(?m)^FROM ' | first)
    let runtime = ($reference | split row 'FROM final AS bench_nu' | get 1 | split row --regex '(?m)^FROM ' | first)
    if ($dockerfile | str contains 'FROM builder_system AS') and ($dockerfile | str contains ' AS final') {
        return $"($dockerfile)\nFROM builder_system AS bench_nu_download($download)FROM final AS bench_nu($runtime)"
    }
    # The earlier PG18 source uses an unnamed final stage based on ppbl-t1:0.
    if not ($dockerfile | str contains 'FROM ppbl-t1:0 AS builder') or not ($dockerfile =~ '(?m)^FROM ppbl-t1:0$') {
        error make {msg: 'unsupported source Dockerfile stages'}
    }
    let tagged = ($dockerfile | str replace --regex '(?m)^FROM ppbl-t1:0$' 'FROM ppbl-t1:0 AS final')
    let tagged = if $tagged =~ '(?m)^COPY bench /bench$' { $tagged } else { $"($tagged)\nCOPY bench /bench\n" }
    $"($tagged)\nFROM ppbl-t1:0 AS bench_nu_download($download)FROM final AS bench_nu($runtime)"
}
