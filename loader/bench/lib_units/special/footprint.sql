\set ON_ERROR_STOP on
-- Physical footprint is diagnostic data, separate from the row/file oracle.
COPY (
    WITH targets(fixture, rel, idx) AS (
        VALUES
            ('function_direct', 'special_probe.target_direct'::regclass,
             'special_probe.target_direct_id_idx'::regclass),
            ('function_toast', 'special_probe.target_toast'::regclass,
             'special_probe.target_toast_id_idx'::regclass),
            ('function_empty', 'special_probe.target_empty'::regclass,
             'special_probe.target_empty_id_idx'::regclass),
            ('function_error', 'special_probe.target_error'::regclass,
             NULL::regclass)
    )
    SELECT t.fixture, :'variant' AS variant, :rep::integer AS rep,
           pg_relation_size(t.rel) AS heap_bytes,
           COALESCE(pg_relation_size(t.idx), 0) AS index_bytes,
           CASE WHEN c.reltoastrelid = 0::oid THEN 0::bigint
                ELSE pg_relation_size(c.reltoastrelid::regclass)
           END AS toast_bytes,
           COALESCE((pg_stat_file(
               current_setting('data_directory') || '/pg_bulkload/' ||
               (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
               t.rel::oid::text || '.loadstatus', true)).size, 0) AS lsf_bytes
    FROM targets AS t JOIN pg_class AS c ON c.oid = t.rel
    ORDER BY t.fixture
) TO STDOUT WITH CSV;
