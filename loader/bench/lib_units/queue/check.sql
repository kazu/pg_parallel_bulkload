\set ON_ERROR_STOP on
DO $$
DECLARE
    extra_rows bigint;
    missing_rows bigint;
    heap_problems bigint;
    index_checks bigint;
BEGIN
    SELECT count(*) INTO extra_rows FROM (
        SELECT * FROM queue_probe.target EXCEPT ALL
        SELECT * FROM queue_probe.source
    ) AS d;
    SELECT count(*) INTO missing_rows FROM (
        SELECT * FROM queue_probe.source EXCEPT ALL
        SELECT * FROM queue_probe.target
    ) AS d;
    SELECT count(*) INTO heap_problems
    FROM verify_heapam('queue_probe.target');
    SELECT count(*) INTO index_checks
    FROM pg_index AS i
    CROSS JOIN LATERAL bt_index_parent_check(
        i.indexrelid, heapallindexed => true, rootdescend => true
    )
    WHERE i.indrelid = 'queue_probe.target'::regclass;
    IF (SELECT count(*) FROM queue_probe.source) <> 300000
       OR (SELECT count(*) FROM queue_probe.target) <> 300000
       OR extra_rows <> 0 OR missing_rows <> 0 OR heap_problems <> 0
       OR index_checks <> 3 THEN
        RAISE EXCEPTION
            'queue mismatch: extra %, missing %, heap %, indexes %',
            extra_rows, missing_rows, heap_problems, index_checks;
    END IF;
END
$$;
