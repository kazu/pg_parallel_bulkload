\set ON_ERROR_STOP on
DO $$
DECLARE
    index_checks bigint;
BEGIN
    SELECT count(*) INTO index_checks
      FROM pg_index AS i
      CROSS JOIN LATERAL bt_index_parent_check(
          i.indexrelid, heapallindexed => true, rootdescend => true
      )
      WHERE i.indrelid = 'writer_probe.empty_target'::regclass;
    IF (SELECT count(*) FROM writer_probe.empty_target) <> 0
       OR pg_relation_size('writer_probe.empty_target') <> 0
       OR index_checks <> 3
       OR (pg_stat_file('/tmp/ppbl-writer-empty.bad', true)).size IS NOT NULL
       OR (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
            (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
            'writer_probe.empty_target'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'empty DIRECT writer left rows, pages, or loadstatus file';
    END IF;
END;
$$;
