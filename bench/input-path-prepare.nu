# Copy production input paths and add the scoped benchmark adapter.
use ./input-path-runtime.nu [allow-pg18-lint append-bench-nu-target]

def main [source: path, destination: path, variant: string] {
    if $variant not-in [old new] { error make {msg: 'variant must be old or new'} }
    let dest = ($destination | path expand)
    if not ($dest | str starts-with $"(pwd)/tmp/") { error make {msg: 'destination must be in repository tmp/'} }
    if ($dest | path exists) { error make {msg: 'destination already exists'} }
    mkdir $dest
    for file in [Cargo.toml Cargo.lock] { cp ($source | path join $file) $dest }
    for entry in [bench parallel parity docker rust-toolchain.toml] {
        let p = ($source | path join $entry)
        if ($p | path exists) { cp -r $p $dest }
    }
    # Old source snapshots do not contain the current Nu measurement scripts.
    for name in [input-path-case.nu input-path.sql seekzstd-prepare.nu] {
        cp (['bench' $name] | path join) ($dest | path join bench $name)
    }
    for crate in [ring loader spike] {
        mkdir ($dest | path join $crate)
        for name in [Cargo.toml build.rs src tests bench benches examples ppbl.control ppbl--0.11.0.sql] {
            let p = ($source | path join $crate $name)
            if ($p | path exists) { cp -r $p ($dest | path join $crate) }
        }
    }
    cp bench/input-path.rs ($dest | path join loader src input_path.rs)
    cp bench/input-path-metrics.rs ($dest | path join ring src input_path_metrics.rs)
    '\npub mod input_path_metrics;' | str replace '\n' (char nl) | save --append ($dest | path join ring src lib.rs)
    cp $"bench/input-path-($variant).rs" ($dest | path join loader src input_path_adapter.rs)
    open --raw bench/input-path-exports.rs | save --append ($dest | path join loader src lib.rs)
    let dockerfile = ($source | path join docker parallel Dockerfile)
    let dockerfile = if ($dockerfile | path exists) { $dockerfile } else { $source | path join parallel Dockerfile }
    open --raw $dockerfile
        | str replace --all 'target=/build/target' 'id=ppbl-input-path-target,sharing=locked,target=/build/target'
        | str replace 'rustc -V && cargo -V &&' 'cargo clean -p ppbl-ring -p ppbl && rustc -V && cargo -V &&'
        | str replace 'cargo fmt -p ppbl-ring -p ppbl --check &&' 'cargo fmt -p ppbl-ring -p ppbl && cargo fmt -p ppbl-ring -p ppbl --check &&'
        | allow-pg18-lint
        | append-bench-nu-target
        | save -f ($dest | path join input-path.Dockerfile)
    let files = (glob ($dest | path join '**/*.rs') | append ($dest | path join Cargo.lock) | sort)
    ^sha256sum ...$files | save -f ($dest | path join input-path-source.sha256)
    print $"prepared ($variant): ($dest)"
}
