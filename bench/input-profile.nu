# Prepare an instrumented COPY. Production sources and library repositories
# are never patched. Build the copy with the existing docker/parallel/Dockerfile.
use ./input-path-runtime.nu [allow-pg18-lint append-bench-nu-target]

def replace-one [file: path, old: string, new: string] {
    let text = (open --raw $file)
    if (($text | split row $old | length) != 2) {
        error make {msg: $"expected one instrumentation anchor in ($file): ($old)"}
    }
    $text | str replace $old $new | save -f $file
}

def main [source: path, destination: path, variant: string] {
    if $variant not-in [old new] { error make {msg: 'variant must be old or new'} }
    if ($destination | path exists) { error make {msg: 'destination must not exist'} }
    let root = (pwd)
    let dest = ($destination | path expand)
    if not ($dest | str starts-with $"($root)/tmp/") {
        error make {msg: 'destination must be inside this repository tmp/'}
    }
    mkdir $dest
    for file in [Cargo.toml Cargo.lock] { cp ($source | path join $file) $dest }
    for entry in [bench parallel parity docker rust-toolchain.toml] {
        let p = ($source | path join $entry)
        if ($p | path exists) { cp -r $p $dest }
    }
    # Both instrumented images must execute the same current measurement code.
    for name in [case.nu seekzstd-prepare.nu seekzstd-probe.nu schema.sql copy.sql] {
        cp (['bench' $name] | path join) ($dest | path join bench $name)
    }
    for crate in [ring loader spike] {
        mkdir ($dest | path join $crate)
        for name in [Cargo.toml build.rs src tests bench benches examples ppbl.control ppbl--0.11.0.sql] {
            let p = ($source | path join $crate $name)
            if ($p | path exists) { cp -r $p ($dest | path join $crate) }
        }
    }
    # Retain the existing build, lint and regression gates; formatting is
    # applied only inside the instrumented build context before those gates.
    let dockerfile = ($source | path join docker parallel Dockerfile)
    let dockerfile = if ($dockerfile | path exists) { $dockerfile } else { $source | path join parallel Dockerfile }
    open --raw $dockerfile | str replace 'cargo fmt -p ppbl-ring -p ppbl --check &&' 'cargo fmt -p ppbl-ring -p ppbl && cargo fmt -p ppbl-ring -p ppbl --check &&' | allow-pg18-lint | append-bench-nu-target | save -f ($dest | path join input-profile.Dockerfile)
    cp bench/input-profile.rs ($dest | path join ring src input_profile.rs)
    let lib = ($dest | path join ring src lib.rs)
    'pub mod input_profile;' | save --append $lib
    let api = ($dest | path join loader src lib.rs)
    let entry = 'pub unsafe extern "C-unwind" fn ppbl_load(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {'
    replace-one $api $entry ($entry + "\n    let _input_profile = ppbl_ring::input_profile::Session::new();")
    let load = ($dest | path join loader src load.rs)
    let worker = 'pub fn worker_main(ctx: &mut WorkerContext) {'
    replace-one $load $worker ($worker + "\n    let _input_profile = ppbl_ring::input_profile::Session::new();")
    replace-one $load '    let path = opts.path.as_str();' "    let _initialization = ppbl_ring::input_profile::Scope::new(\"initialization\");\n    let path = opts.path.as_str();"
    replace-one $load '    let nframes = input.table().len();' "    let nframes = input.table().len();\n    eprintln!(\"PPBL_INPUT_PROFILE_EXPECT,{nworkers},{nframes}\");"
    replace-one $load '    let max_frame_bytes = input.table().max_frame_bytes();' "    drop(_initialization);\n    let max_frame_bytes = input.table().max_frame_bytes();"
    let frames = ($dest | path join ring src frames.rs)
    let count = '    ) -> Result<u64, FrameError> {'
    replace-one $frames $count ($count + "\n        let _profile = crate::input_profile::Scope::new(\"frame0_count\");")
    if $variant == old {
        let open = '    pub fn open(path: impl AsRef<Path>) -> Result<FrameReader, FrameError> {'
        replace-one $frames $open ($open + "\n        let _profile = crate::input_profile::Scope::new(\"open\");")
        let read = '    pub fn read_into(&mut self, i: usize, out: &mut Vec<u8>) -> Result<(), FrameError> {'
        replace-one $frames $read ($read + "\n        let _profile = crate::input_profile::Scope::new(\"frame_read_decode\");\n        let _read_profile = crate::input_profile::Scope::new(\"compressed_read\");")
        replace-one $frames '        let read = Instant::now();' "        drop(_read_profile);\n        let _decode_profile = crate::input_profile::Scope::new(\"decode\");\n        let read = Instant::now();"
    } else {
        let open = '    pub fn open_with(path: impl AsRef<Path>, stride: Option<u32>) -> Result<Self, FrameError> {'
        replace-one $frames $open ($open + "\n        let _profile = crate::input_profile::Scope::new(\"open\");")
        let read = "    fn read_to(&mut self, i: usize, out: &mut RecordBuffer<'_>) -> Result<(), FrameError> {"
        replace-one $frames $read ($read + "\n        let _profile = crate::input_profile::Scope::new(\"local_frame_records_write\");")
        let input = ($dest | path join loader src input.rs)
        replace-one $input '                .spawn(move || {' "                .spawn(move || {\n                    let _profile_session = ppbl_ring::input_profile::Session::new();"
        replace-one $input '                            factory.reader(first)' "                            let _profile = ppbl_ring::input_profile::Scope::new(\"reader_reuse\");\n                            factory.reader(first)"
        replace-one $input '                            while h.state.load(Ordering::Acquire) != EMPTY {' "                            let _wait_profile = ppbl_ring::input_profile::Scope::new(\"producer_slot_wait\");\n                            while h.state.load(Ordering::Acquire) != EMPTY {"
        replace-one $input '                            let start = Instant::now();' "                            drop(_wait_profile);\n                            let _write_profile = ppbl_ring::input_profile::Scope::new(\"frame_records_write\");\n                            let start = Instant::now();"
        replace-one $input '                            h.frame.store(frame, Ordering::Relaxed);' "                            drop(_write_profile);\n                            h.frame.store(frame, Ordering::Relaxed);"
        replace-one $input '                                Ok(Ok((bytes, records))) => {' "                                Ok(Ok((bytes, records))) => {\n                                    let _profile = ppbl_ring::input_profile::Scope::new(\"producer_publish\");"
        let release = "impl Drop for Lease {\n    fn drop(&mut self) {"
        replace-one $input $release ($release + "\n        let _profile = ppbl_ring::input_profile::Scope::new(\"consumer_release\");")
        let wait = 'fn wait_ready(slot: shm::Region, layout: Layout, frame: usize) -> Result<(), FrameError> {'
        replace-one $input $wait ($wait + "\n    let _profile = ppbl_ring::input_profile::Scope::new(\"consumer_input_wait\");")
    }
    let files = (glob ($dest | path join '**/*.rs') | append ($dest | path join Cargo.lock) | sort)
    ^sha256sum ...$files | save -f ($dest | path join input-profile-source.sha256)
    print $"instrumented ($variant) source: ($dest)"
}
