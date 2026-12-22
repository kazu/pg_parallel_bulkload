\set ON_ERROR_STOP on
\ir setup.sql
DROP INDEX writer_probe.writer_probe_target_bucket;
CREATE INDEX writer_probe_target_bucket ON writer_probe.target (bucket);

-- PostgreSQL COPY builds the reference index under the same duplicate keys.
CREATE TABLE writer_probe.copy_reference (LIKE writer_probe.target INCLUDING ALL);
\copy (SELECT id, observed_at, label, bucket FROM writer_probe.expected ORDER BY id) TO '/tmp/ppbl-writer-duplicate-reference.csv' WITH (FORMAT csv)
\copy writer_probe.copy_reference FROM '/tmp/ppbl-writer-duplicate-reference.csv' WITH (FORMAT csv)
SELECT stage, num_dup_new, num_dup_old
FROM probe_buffered_writer('writer_probe.source'::regclass, 'writer_probe.target');

DO $check$
DECLARE
    missing bigint;
    extra bigint;
    target_indexed bigint;
    reference_indexed bigint;
    heap_problems bigint;
BEGIN
    SELECT count(*) INTO missing FROM (
        SELECT * FROM writer_probe.copy_reference
        EXCEPT ALL SELECT * FROM writer_probe.target
    ) AS rows;
    SELECT count(*) INTO extra FROM (
        SELECT * FROM writer_probe.target
        EXCEPT ALL SELECT * FROM writer_probe.copy_reference
    ) AS rows;
    SELECT count(*) INTO target_indexed
    FROM pg_index i
    CROSS JOIN LATERAL bt_index_parent_check(
        i.indexrelid, heapallindexed => true, rootdescend => true
    )
    WHERE i.indrelid = 'writer_probe.target'::regclass;
    SELECT count(*) INTO reference_indexed
    FROM pg_index i
    CROSS JOIN LATERAL bt_index_parent_check(
        i.indexrelid, heapallindexed => true, rootdescend => true
    )
    WHERE i.indrelid = 'writer_probe.copy_reference'::regclass;
    SELECT count(*) INTO heap_problems
    FROM verify_heapam('writer_probe.target');
    IF missing <> 0 OR extra <> 0 OR target_indexed <> 3
       OR reference_indexed <> 3 OR heap_problems <> 0 THEN
        RAISE EXCEPTION 'duplicate bucket mismatch: missing %, extra %, target indexes %, copy indexes %, heap %',
            missing, extra, target_indexed, reference_indexed, heap_problems;
    END IF;
END
$check$;
