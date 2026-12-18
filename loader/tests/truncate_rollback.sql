\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
DROP SCHEMA IF EXISTS truncate_test CASCADE;
CREATE SCHEMA truncate_test;
CREATE TABLE truncate_test.ppbl (id bigint, observed_at timestamp, label text, bucket integer);
CREATE TABLE truncate_test.upstream (LIKE truncate_test.ppbl);
CREATE INDEX ppbl_id ON truncate_test.ppbl(id);
CREATE INDEX upstream_id ON truncate_test.upstream(id);
INSERT INTO truncate_test.ppbl VALUES (-1, '2000-01-01', 'seed', -1);
INSERT INTO truncate_test.upstream SELECT * FROM truncate_test.ppbl;
CREATE FUNCTION truncate_test.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
BEGIN;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=1000', 'WRITER=DIRECT', 'TRUNCATE=YES']);
ROLLBACK;
BEGIN;
SAVEPOINT before_load;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=1000', 'WRITER=DIRECT', 'TRUNCATE=YES']);
ROLLBACK TO before_load;
COMMIT;
DO $$ BEGIN
    IF (SELECT count(*) FROM truncate_test.ppbl WHERE id = -1) <> 1
       OR (SELECT count(*) FROM truncate_test.ppbl) <> 1
       OR EXISTS (SELECT * FROM truncate_test.ppbl EXCEPT ALL SELECT * FROM truncate_test.upstream)
       OR EXISTS (SELECT * FROM truncate_test.upstream EXCEPT ALL SELECT * FROM truncate_test.ppbl)
    THEN RAISE EXCEPTION 'TRUNCATE rollback mismatch'; END IF;
END $$;
SELECT current_setting('max_prepared_transactions')::int > 0 AS prepared_enabled \gset
\if :prepared_enabled
BEGIN;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=1000', 'WRITER=DIRECT', 'TRUNCATE=YES']);
PREPARE TRANSACTION 'truncate_test_commit';
COMMIT PREPARED 'truncate_test_commit';
BEGIN;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=500', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=500', 'WRITER=DIRECT', 'TRUNCATE=YES']);
PREPARE TRANSACTION 'truncate_test_rollback';
ROLLBACK PREPARED 'truncate_test_rollback';
BEGIN;
SAVEPOINT before_load;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=250', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=250', 'WRITER=DIRECT', 'TRUNCATE=YES']);
ROLLBACK TO before_load;
PREPARE TRANSACTION 'truncate_test_subabort';
COMMIT PREPARED 'truncate_test_subabort';
DO $$ BEGIN
    IF (SELECT count(*) FROM truncate_test.ppbl) <> 1000
       OR EXISTS (SELECT * FROM truncate_test.ppbl EXCEPT ALL SELECT * FROM truncate_test.upstream)
       OR EXISTS (SELECT * FROM truncate_test.upstream EXCEPT ALL SELECT * FROM truncate_test.ppbl)
    THEN RAISE EXCEPTION 'prepared transaction mismatch'; END IF;
END $$;
\endif
