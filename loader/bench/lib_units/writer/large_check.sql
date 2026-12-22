\set ON_ERROR_STOP on
\ir check.sql
DO $$
BEGIN
    IF (SELECT count(*) FROM writer_probe.source) <> 40000
       OR (SELECT count(*) FROM writer_probe.target) <> 40200
       OR (pg_stat_file('/tmp/ppbl-writer-probe.bad', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'writer 40k fixture count or badfile mismatch';
    END IF;
END;
$$;
