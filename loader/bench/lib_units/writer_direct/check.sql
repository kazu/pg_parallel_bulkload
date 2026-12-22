\set ON_ERROR_STOP on
\ir ../writer/check.sql
DO $$
DECLARE
    blocks bigint;
    last_block bigint;
BEGIN
    SELECT pg_relation_size('writer_probe.target') / current_setting('block_size')::bigint
      INTO blocks;
    SELECT max(split_part(btrim(ctid::text, '()'), ',', 1)::bigint)
      INTO last_block FROM writer_probe.target;
    IF (SELECT count(*) FROM writer_probe.source) <> 40000
       OR (SELECT count(*) FROM writer_probe.target) <> 40200
       OR blocks <= 1024 OR blocks <> last_block + 1
       OR (pg_stat_file('/tmp/ppbl-writer-probe.bad', true)).size IS NOT NULL
       OR (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
            (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
            'writer_probe.target'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'DIRECT writer rows, extent, badfile, or loadstatus mismatch: blocks %, last %',
            blocks, last_block;
    END IF;
END;
$$;
