\set ON_ERROR_STOP on
-- direct.sql prepares the reference rows, the loader function, and amcheck.
DROP TABLE IF EXISTS direct.buffered_append;
DROP TABLE IF EXISTS direct.buffered_append_reference;
CREATE TABLE direct.buffered_append (LIKE direct.reference);
CREATE TABLE direct.buffered_append_reference (LIKE direct.reference);
INSERT INTO direct.buffered_append
SELECT id + 10000000, observed_at, label, bucket FROM direct.reference LIMIT 1000;
INSERT INTO direct.buffered_append_reference TABLE direct.buffered_append;
CREATE UNIQUE INDEX buffered_append_id ON direct.buffered_append (id);
CREATE INDEX buffered_append_time ON direct.buffered_append (observed_at);
CREATE INDEX buffered_append_bucket ON direct.buffered_append (bucket);
COPY direct.buffered_append_reference FROM '/bench-data/sample-input.data' WITH (FORMAT csv);
SELECT count AS loaded_rows FROM ppbl.load(ARRAY[
    'INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=direct.buffered_append',
    'TYPE=CSV',
    'WRITER=BUFFERED',
    'PARALLEL_WORKERS=4',
    'BATCH_BYTES=65536'
]);
DO $$
DECLARE
    extra_rows bigint;
    missing_rows bigint;
    heap_problems bigint;
    index_problems bigint;
    old_rows bigint;
    new_rows bigint;
BEGIN
    SELECT count(*) INTO extra_rows FROM (
        SELECT * FROM direct.buffered_append EXCEPT ALL
        SELECT * FROM direct.buffered_append_reference
    ) d;
    SELECT count(*) INTO missing_rows FROM (
        SELECT * FROM direct.buffered_append_reference EXCEPT ALL
        SELECT * FROM direct.buffered_append
    ) d;
    SELECT count(*) INTO heap_problems
    FROM verify_heapam('direct.buffered_append');
    SELECT count(*) INTO index_problems
    FROM pg_index i
    CROSS JOIN LATERAL bt_index_parent_check(
        i.indexrelid, heapallindexed => true, rootdescend => true
    )
    WHERE i.indrelid = 'direct.buffered_append'::regclass;
    PERFORM set_config('enable_seqscan', 'off', true);
    SELECT count(*) INTO old_rows FROM direct.buffered_append
    WHERE id > 10000000;
    SELECT count(*) INTO new_rows FROM direct.buffered_append
    WHERE id <= 10000000;
    IF extra_rows <> 0 OR missing_rows <> 0 OR heap_problems <> 0
       OR index_problems <> 3 OR old_rows <> 1000
       OR new_rows <> (SELECT count(*) FROM direct.reference) THEN
        RAISE EXCEPTION 'BUFFERED append mismatch: extra %, missing %, heap %, indexes %, old %, new %',
            extra_rows, missing_rows, heap_problems, index_problems, old_rows, new_rows;
    END IF;
END;
$$;
