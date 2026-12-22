#!/usr/bin/env nu

def file_contains [path: string, needle: string] {
    ($path | path exists) and ((open --raw $path) | str contains $needle)
}

def read_exit [path: string] {
    if ($path | path exists) { open --raw $path | str trim } else { '' }
}

def main [kind: string, writer: string, warm: string, role: string, status: string] {
    if $status == '0' { print 'PASS'; return }
    let destination = ($env.PARITY_RESULTS? | default 'tmp/t2-results') | path join 'integrity'
    let baseline_loader = '/usr/lib/postgresql/18/bin/pg_bulkload'
    let loader = ($env.PARITY_LOADER? | default $baseline_loader)
    let row_kind = if $role == 'candidate' and $loader != $baseline_loader {'include_refused'} else {$kind}
    if $row_kind == 'include_refused' {
        let results_path = ($destination | path join 'results.csv')
        let baseline_ok = if ($results_path | path exists) {
            open --raw $results_path | from csv | any {|row| $row.kind == $kind and $row.writer == $writer and $row.warm == $warm and $row.role == 'baseline' and $row.classification == 'KNOWN_BASELINE_INCLUDE_CRASH' and ($row.exit | into string) =~ '^[0-9]+$' }
        } else { false }
        if $writer != 'BUFFERED' or not $baseline_ok { print 'FAIL'; exit 1 }
    }
    let prefix = ($destination | path join $"($kind)-($writer)-($warm)" $role)
    let allowed = (open --raw parity/allowlist.tsv | from tsv |
        where {|row| $row.kind == $row_kind and $row.worker_exit == $status})
    for entry in $allowed {
        if $kind == 'ordinary' and ($"($prefix)-vacuum.wal" | path exists) {
            if $role == 'baseline' and not ($"($prefix)-contents.csv" | path exists) { continue }
            let exits_match = (read_exit $"($prefix)-load.exit") == $entry.load_exit and (read_exit $"($prefix)-check.exit") == $entry.logical_exit and (read_exit $"($prefix)-physical.exit") == $entry.physical_exit
            if not $exits_match { continue }
            if $role == 'candidate' {
                let bad = $"($prefix)-bad.diff"
                let dup = $"($prefix)-dup.diff"
                let diffs_match = ($bad | path exists) and ($dup | path exists) and (open --raw $bad | is-empty) and (open --raw $dup | is-empty)
                if not $diffs_match { continue }
            }
            let errors = (open --raw $"($prefix)-physical.log" | lines |
                where $it =~ 'ERROR:' | each {|line| $line | str replace -r '^.*ERROR:  ' ''} | str join (char nl))
            if $errors != $entry.diagnostic { continue }
            print 'KNOWN_BASELINE_INDEX_FAILURE'
            return
        } else if $row_kind == 'include_refused' {
            let server = ($destination | path join $"($kind)-($writer)-($warm)-($role)-server.log")
            if not ($server | path exists) and (file_contains $"($prefix).stderr" $entry.diagnostic) {
                print 'KNOWN_CANDIDATE_INCLUDE_REFUSED'
                return
            }
        } else if $kind == 'include' {
            let server = ($destination | path join $"($kind)-($writer)-($warm)-($role)-server.log")
            if (file_contains $server $entry.diagnostic) {
                print 'KNOWN_BASELINE_INCLUDE_CRASH'
                return
            }
        }
    }
    print 'FAIL'
    exit 1
}
