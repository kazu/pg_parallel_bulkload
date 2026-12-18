\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE EXTENSION IF NOT EXISTS dblink;
DROP SCHEMA IF EXISTS snapshot_test CASCADE;
CREATE SCHEMA snapshot_test;
CREATE TABLE snapshot_test.ppbl (id bigint, observed_at timestamp, label text, bucket integer);
CREATE TABLE snapshot_test.upstream (LIKE snapshot_test.ppbl);
CREATE FUNCTION snapshot_test.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
SELECT dblink_connect('old_snapshot', format('dbname=%L', current_database()));
SELECT dblink_exec('old_snapshot', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT * FROM dblink('old_snapshot', 'SELECT count(*) FROM pg_class') AS s(n bigint);
SELECT count FROM snapshot_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=snapshot_test.ppbl', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=snapshot_test.upstream', 'TYPE=CSV', 'LIMIT=1000', 'WRITER=DIRECT']);
DO $$ DECLARE observed record; BEGIN
    SELECT * INTO observed FROM dblink('old_snapshot',
        'SELECT (SELECT count(*) FROM snapshot_test.ppbl), (SELECT count(*) FROM snapshot_test.upstream)')
        AS s(ppbl_rows bigint, upstream_rows bigint);
    RAISE NOTICE 'rows visible to old snapshot: ppbl %, pg_bulkload %',
        observed.ppbl_rows, observed.upstream_rows;
    IF observed.ppbl_rows <> 0 OR observed.upstream_rows <> 0
       OR (SELECT count(*) FROM snapshot_test.ppbl) <> 1000
       OR (SELECT count(*) FROM snapshot_test.upstream) <> 1000 THEN
        RAISE EXCEPTION 'old snapshot visibility mismatch: %', observed;
    END IF;
END $$;
SELECT dblink_exec('old_snapshot', 'COMMIT');
SELECT dblink_disconnect('old_snapshot');
