use std/assert
use ./input-path-runtime.nu [allow-pg18-lint append-bench-nu-target]

def main [] {
    let source = "FROM ppbl-t1:0 AS builder_system\nFROM builder_system AS builder_test\nFROM builder_test AS builder\nFROM ppbl-t1:0 AS final\nCOPY --from=builder /out/ppbl.so /lib/ppbl.so\n"
    let result = ($source | append-bench-nu-target)
    let stages = ($result | lines | where $it =~ '^FROM ')
    assert equal ($stages | length) 6
    assert equal ($stages | where $it == 'FROM builder_system AS builder_test' | length) 1
    assert equal ($stages | last 2) ['FROM builder_system AS bench_nu_download' 'FROM final AS bench_nu']
    assert equal ($result | append-bench-nu-target) $result

    let legacy = "FROM ppbl-t1:0 AS builder\nFROM ppbl-t1:0\nCOPY --from=builder /out/ppbl.so /lib/ppbl.so\n"
    let legacy_result = ($legacy | append-bench-nu-target)
    assert ($legacy_result | str contains 'FROM ppbl-t1:0 AS final')
    assert ($legacy_result | str contains 'COPY bench /bench')
    assert equal ($legacy_result | lines | where $it =~ '^FROM ' | length) 4

    let lint = '--features ppbl/pg18,ppbl/probe -- -D warnings'
    assert equal ($lint | allow-pg18-lint) $"($lint) -A clippy::field_reassign_with_default"
    assert equal ('--features ppbl/pg19,ppbl/probe -- -D warnings' | allow-pg18-lint) '--features ppbl/pg19,ppbl/probe -- -D warnings'
    print 'input path Dockerfile stages and scoped PG18 lint passed'
}
