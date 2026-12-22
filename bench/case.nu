#!/usr/bin/env nu

const kinds = [narrow toast indexes duplicate_old duplicate_new check filter special collation fixed tbl]
const loaders = [direct parallel buffered copy_indexed copy_build]
const columns = [wal kind loader stage repeat status load_seconds source_rows input_bytes wal_bytes relation_bytes vacuum_seconds]

def run-psql [args: list<string>] {
    let command = (['psql' '-X' '-v' 'ON_ERROR_STOP=1' '-d' 'postgres'] | append $args)
    let result = (do { run-external ($command | first) ...($command | skip 1) } | complete)
    if $result.exit_code != 0 { error make {msg: $result.stderr} }
    $result.stdout
}

def sql-value [sql: string] {
    run-psql [-Atc $sql] | str trim
}

def result-row [values: record, destination: string] {
    let row = ($columns | each {|name| $values | get $name} | str join ',')
    $"($row)\n" | save -f $"($destination)/result.csv"
    print $row
}

def cpu-usage [] {
    open --raw /sys/fs/cgroup/cpu.stat | lines | first | split row ' ' | last
}

def loader-command [input: string, destination: string, kind: string, loader: string] {
    if ($loader | str starts-with 'copy_') {
        return {exe: psql args: [-X -v ON_ERROR_STOP=1 -d postgres -At -v $"kind=($kind)" -v $"loader=($loader)" -v $"input=($input)" -f /bench/copy.sql] fifo: null swap: false}
    }
    let writer = (if $loader == buffered {'BUFFERED'} else {'DIRECT'})
    let multi = (if $loader == parallel {'YES'} else {'NO'})
    let control = $"($destination)/load.ctl"
    let raw_loader = ($env.BENCH_LOADER? | default 'pg_bulkload')
    let fifo = (if ($input | str ends-with '.seek.zst') and $raw_loader == 'pg_bulkload' {$"($destination)/input.fifo"} else {null})
    let control_input = ($fifo | default $input)
    mut lines = [$"INPUT=($control_input)" 'OUTPUT=bench.packed' $"WRITER=($writer)" $"MULTI_PROCESS=($multi)"]
    if $kind == fixed {
        $lines = ($lines | append ['TYPE=BINARY' 'PRESERVE_BLANKS=NO' 'COL=CHAR(20)' 'COL=CHAR(19)' 'COL=CHAR(15)' 'COL=CHAR(14)' 'COL=CHAR(20)' 'COL=CHAR(11)' 'COL=CHAR(10)' 'COL=CHAR(10)' 'COL=CHAR(10)' 'COL=CHAR(60)' 'COL=CHAR(192)' 'COL=CHAR(540)'])
    } else if $kind == tbl {
        $lines = ($lines | append ['TYPE=CSV' 'DELIMITER=|'])
    } else {
        $lines = ($lines | append 'TYPE=CSV')
    }
    if $kind == check { $lines = ($lines | append 'CHECK_CONSTRAINTS=YES') }
    if ($env.BENCH_TRUNCATE? | default '0') != '0' { $lines = ($lines | append 'TRUNCATE=YES') }
    if $kind == filter { $lines = ($lines | append 'FILTER=bench.apply_filter(bigint,timestamp,varchar,varchar,varchar,integer,integer,integer,integer,varchar,varchar,varchar)') }
    if ($kind | str starts-with 'duplicate_') {
        $lines = ($lines | append ['DUPLICATE_ERRORS=INFINITE' $"ON_DUPLICATE_KEEP=($kind | str replace 'duplicate_' '')"])
    }
    $"($lines | str join (char nl))\n" | save -f $control
    let is_adapter = ($raw_loader in ['/parity/loader.sh' '/parity/loader.nu'])
    let effective = (if $is_adapter { $env.PARITY_LOADER? | default '/usr/lib/postgresql/18/bin/pg_bulkload' } else {$raw_loader})
    let is_ppbl = ($effective in ['/parity/ppbl-loader.sh' '/parity/ppbl-loader.nu'])
    mut exe = (if $is_ppbl {'/usr/lib/postgresql/18/bin/pg_bulkload'} else {$effective})
    mut prefix = []
    if $is_adapter {
        if ($env.PARITY_WORKERS_FLAG? | default '') != '' { $prefix = [$env.PARITY_WORKERS_FLAG $env.PARITY_WORKERS] }
    }
    mut args = ($prefix | append [-d postgres $control -l $"($destination)/load.log" -P $"($destination)/parse.bad" -u $"($destination)/duplicate.bad"])
    if $is_ppbl {
        if ($env.PARITY_WORKERS? | default '') != '' and ($env.PARITY_WORKERS_FLAG? | default '') == '' {
            $args = ($args | append [-o $"PARALLEL_WORKERS=($env.PARITY_WORKERS)"])
        }
        for option in ($env.PARITY_LOADER_OPTS? | default '' | split row -r '\s+' | where $it != '') {
            $args = ($args | append [-o $option])
        }
    }
    {exe: $exe args: $args fifo: $fifo swap: ($is_ppbl and ($env.PPBL_LIBRARY_PREPARED? | default '') == '')}
}

def wait-marker [path: string] {
    while not ($path | path exists) { sleep 50ms }
}

def main [kind: string, loader: string, stage: int, repeat: int] {
    if $kind not-in $kinds or $loader not-in $loaders or $stage < 0 or $stage > 4 {
        error make {msg: 'invalid benchmark case'}
    }
    let wal = (sql-value 'SHOW wal_level')
    let suite = ($env.BENCH_SUITE? | default 'baseline')
    let destination = $"/bench-data/results/($suite)/($wal)-($kind)-($loader)-($stage)-($repeat)"
    mkdir $destination
    try {
    let data_kind = (if $kind == toast {'toast'} else if $kind == fixed {'fixed'} else if ($kind | str starts-with 'duplicate_') {'duplicate'} else if $kind == tbl {'tbl'} else {'csv'})
    let suffix = ($env.BENCH_INPUT_SUFFIX? | default '.data')
    let input = (if $kind == tbl and $suffix == '.seek.zst' {'/bench-data/tbl-input.tbl.seek.zst'} else {$"/bench-data/($data_kind)-input($suffix)"})
    if not ($input | path exists) or ((ls $input | get size | first) == 0B) { error make {msg: $"missing or empty input ($input)"} }
    let ready = $"/bench-data/($data_kind)-input.ready"
    if ($"($destination)/result.csv" | path exists) {
        if (open --raw $ready) != (open --raw $"($destination)/input.ready") { error make {msg: 'input identity changed'} }
        let saved = (open --raw $"($destination)/result.csv" | str trim)
        print $saved
        if (($saved | split row ',') | get 5) != 'ok' { error make {msg: 'saved benchmark case failed'} }
        return
    }
    cp $ready $"($destination)/input.ready"
    let schema = (do { ^psql -X -v ON_ERROR_STOP=1 -d postgres -v $"kind=($kind)" -f /bench/schema.sql } | complete)
    $"($schema.stdout)($schema.stderr)" | save -f $"($destination)/setup.log"
    if $schema.exit_code != 0 { error make {msg: 'schema setup failed'} }
    for seed in 1..$stage {
        let seed_kind = (if $kind == toast {'toast'} else {'csv'})
        let meta = $"($destination)/seed($seed).meta"
        let fifo = $"($destination)/seed($seed).fifo"
        let exit_file = $"($destination)/seed($seed).exit"
        let input_bytes = (open --raw /bench-data/input.bytes | str trim)
        let offset = ((-1 * $seed * 1000000000) | into string)
        let mkfifo = (do { ^mkfifo $fifo } | complete)
        if $mkfifo.exit_code != 0 { error make {msg: $"seed FIFO failed: ($mkfifo.stderr)"} }
        let generator = (job spawn -k {
            let status = (try { ^/bench-data/generate $seed_kind $input_bytes $offset o> $fifo e> $meta; 0 } catch {|failure| $failure.exit_code? | default 1 })
            $"($status)\n" | save -f $exit_file
        })
        let result = (do { ^cat $fifo | ^psql -X -v ON_ERROR_STOP=1 -d postgres -c 'COPY bench.packed FROM STDIN WITH (FORMAT csv)' } | complete)
        $"($result.stdout)($result.stderr)" | save --append $"($destination)/setup.log"
        if $result.exit_code != 0 { job kill $generator; rm -f $fifo; error make {msg: 'seed COPY failed'} }
        for attempt in 1..40 {
            if ($exit_file | path exists) { break }
            sleep 50ms
        }
        rm -f $fifo
        if not ($exit_file | path exists) or (open --raw $exit_file | str trim) != '0' { error make {msg: 'seed generator failed'} }
    }
    (sql-value 'SELECT count(*) FROM bench.packed') + "\n" | save -f $"($destination)/existing.rows"
    (sql-value "SELECT pg_total_relation_size('bench.packed')") + "\n" | save -f $"($destination)/existing.bytes"
    run-psql [-c CHECKPOINT] | save --append $"($destination)/setup.log"
    let evict = (do { ^/bench-data/generate evict $input } | complete)
    if $evict.exit_code != 0 { error make {msg: $"input eviction failed: ($evict.stderr)"} }
    let cache = (do { ^fincore $input } | complete)
    $cache.stdout | save -f $"($destination)/input-cache.txt"
    if $cache.exit_code != 0 { error make {msg: $"fincore failed: ($cache.stderr)"} }
    let wal_before = (sql-value 'SELECT wal_bytes::numeric FROM pg_stat_wal' | into int)
    open --raw /sys/fs/cgroup/io.stat | save -f $"($destination)/load-io-before"
    open --raw /sys/fs/cgroup/cpu.stat | save -f $"($destination)/load-cpu-before"
    open --raw /proc/stat | save -f $"($destination)/load-stat-before"
    '' | save -f $"($destination)/load-cpu-samples"
    let command = (loader-command $input $destination $kind $loader)
    if $command.swap {
        let swap = (do { ^psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /parity/ppbl-swap.sql } | complete)
        $"($swap.stdout)($swap.stderr)" | save --append ($env.PPBL_SWAP_LOG? | default '/tmp/ppbl-swap.log')
        if $swap.exit_code != 0 { error make {msg: 'ppbl function swap failed'} }
    }
    mut fifo_job = -1
    if $command.fifo != null {
        ^mkfifo $command.fifo
        $fifo_job = (job spawn -k { ^zstd -dc $input o> $command.fifo })
    }
    let sampler = (job spawn -k {
        loop {
            let epoch = ((date now | into int) / 1000000000)
            $"($epoch) (cpu-usage)\n" | save --append $"($destination)/load-cpu-samples"
            sleep 100ms
        }
    })
    if ($env.MEASURE_PROFILE? | default '0') == '1' {
        touch $"($destination)/load.ready"
        wait-marker $"($destination)/load.go"
    }
    let started = (date now)
    let load_stdout = $"($destination)/load.stdout"
    let load_stderr = $"($destination)/load.stderr"
    let status_code = (try { run-external $command.exe ...$command.args o> $load_stdout e> $load_stderr; 0 } catch {|failure| $failure.exit_code? | default 1 })
    let seconds = (((date now) - $started) / 1sec)
    try { job kill $sampler } catch { }
    if $fifo_job >= 0 { try { job kill $fifo_job } catch { }; rm -f $command.fifo }
    $"($seconds)\n" | save -f $"($destination)/load.seconds"
    $"($status_code)\n" | save -f $"($destination)/load.exit"
    if $command.swap {
        let restore = (do { ^psql -X -q -v ON_ERROR_STOP=1 -d postgres -f /parity/ppbl-restore.sql } | complete)
        $"($restore.stdout)($restore.stderr)" | save --append ($env.PPBL_SWAP_LOG? | default '/tmp/ppbl-swap.log')
        if $restore.exit_code != 0 { error make {msg: 'ppbl function restore failed'} }
    }
    if ($env.MEASURE_PROFILE? | default '0') == '1' {
        touch $"($destination)/load.done"
        wait-marker $"($destination)/profile.done"
    }
    let status = (if $status_code == 3 and ($kind | str starts-with 'duplicate_') and not ($"($destination)/parse.bad" | path exists) {0} else if $status_code == 3 and ($kind | str starts-with 'duplicate_') and ((ls $"($destination)/parse.bad" | get size | first) == 0B) {0} else {$status_code})
    open --raw /sys/fs/cgroup/io.stat | save -f $"($destination)/load-io-after"
    open --raw /proc/stat | save -f $"($destination)/load-stat-after"
    open --raw /sys/fs/cgroup/cpu.stat | save -f $"($destination)/load-cpu-after"
    let wal_after = (sql-value 'SELECT wal_bytes::numeric FROM pg_stat_wal' | into int)
    if $status != 0 {
        result-row {wal: $wal kind: $kind loader: $loader stage: $stage repeat: $repeat status: $"failed_($status)" load_seconds: $seconds source_rows: 0 input_bytes: 0 wal_bytes: 0 relation_bytes: 0 vacuum_seconds: 0} $destination
        error make {msg: $"load failed: ($status)"}
    }
    let source_rows = (open --raw $"/bench-data/($data_kind)-input.meta" | lines | first | split row ' ' | first | str replace 'rows=' '' | into int)
    open --raw /sys/fs/cgroup/io.stat | save -f $"($destination)/vacuum-io-before"
    let vacuum_start = (date now)
    let vacuum = (do { ^psql -X -v ON_ERROR_STOP=1 -d postgres -c 'VACUUM (FREEZE, ANALYZE) bench.packed' -c CHECKPOINT } | complete)
    let vacuum_seconds = (((date now) - $vacuum_start) / 1sec)
    $"($vacuum.stdout)($vacuum.stderr)" | save -f $"($destination)/vacuum.log"
    $"($vacuum_seconds)\n" | save -f $"($destination)/vacuum.seconds"
    if $vacuum.exit_code != 0 { error make {msg: 'VACUUM failed'} }
    open --raw /sys/fs/cgroup/io.stat | save -f $"($destination)/vacuum-io-after"
    let bytes = (ls $input | get size | first | into int)
    let size = (sql-value "SELECT pg_total_relation_size('bench.packed')" | into int)
    result-row {wal: $wal kind: $kind loader: $loader stage: $stage repeat: $repeat status: ok load_seconds: $seconds source_rows: $source_rows input_bytes: $bytes wal_bytes: ($wal_after - $wal_before) relation_bytes: $size vacuum_seconds: $vacuum_seconds} $destination
    } catch {|failure|
        if not ($"($destination)/result.csv" | path exists) {
            let seconds = (if ($"($destination)/load.seconds" | path exists) {open --raw $"($destination)/load.seconds" | str trim} else {'0'})
            let code = ($failure.exit_code? | default 1)
            result-row {wal: $wal kind: $kind loader: $loader stage: $stage repeat: $repeat status: $"error_($code)" load_seconds: $seconds source_rows: 0 input_bytes: 0 wal_bytes: 0 relation_bytes: 0 vacuum_seconds: 0} $destination
        }
        error make {msg: $failure.msg}
    }
}
