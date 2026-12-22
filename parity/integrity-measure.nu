#!/usr/bin/env nu

def capture [argv: list<string>, stdout_path: string, stderr_path: string] {
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    $result.stdout | save -f $stdout_path
    $result.stderr | save -f $stderr_path
    $result.exit_code
}

def psql [args: list<string>] {
    let argv = ['psql' '-X' '-v' 'ON_ERROR_STOP=1' '-d' 'postgres'] ++ $args
    let result = (run-external ($argv | first) ...($argv | skip 1) | complete)
    if $result.exit_code != 0 {
        error make {msg: $result.stderr}
    }
    $result.stdout
}

def main [action: string, prefix: string, role?: string] {
    if $action == 'load' {
        let command = if $role == 'baseline' {
            ['/usr/lib/postgresql/18/bin/pg_bulkload']
        } else {
            ['nu' '/parity/loader.nu']
        }
        let argv = ['/usr/bin/time' '-v'] ++ $command ++ [
            '-d' 'postgres' $"($prefix).ctl"
            '-l' $"($prefix).log" '-P' $"($prefix).bad" '-u' $"($prefix).dup"
        ]
        let status = (capture $argv $"($prefix).stdout" $"($prefix).stderr")
        $"($status)(char nl)" | save -f $"($prefix)-load.exit"
        {role: $role, exit: $status, stdout: $"($prefix).stdout", stderr: $"($prefix).stderr"}
        return
    }
    if $action == 'vacuum' {
        open --raw /sys/fs/cgroup/io.stat | save -f $"($prefix)-vacuum-io-before"
        let before = (psql ['-Atc' 'SELECT pg_current_wal_insert_lsn()'] | str trim)
        let argv = [
            '/usr/bin/time' '-f' '%e' '-o' $"($prefix)-vacuum.seconds"
            'psql' '-X' '-v' 'ON_ERROR_STOP=1' '-d' 'postgres'
            '-c' 'VACUUM (VERBOSE, FREEZE) parity.actual' '-c' 'CHECKPOINT'
        ]
        let status = (capture $argv $"($prefix)-vacuum.log" $"($prefix)-vacuum.stderr")
        open --raw $"($prefix)-vacuum.stderr" | save --append $"($prefix)-vacuum.log"
        if $status != 0 { exit $status }
        let wal_sql = ("SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '" + $before + "')")
        let wal = (psql ['-Atc' $wal_sql])
        $wal | save -f $"($prefix)-vacuum.wal"
        open --raw /sys/fs/cgroup/io.stat | save -f $"($prefix)-vacuum-io-after"
        {exit: $status, before_lsn: $before, seconds_path: $"($prefix)-vacuum.seconds", wal_path: $"($prefix)-vacuum.wal"}
        return
    }
    error make {msg: $"unknown action: ($action)"}
}
