\set ON_ERROR_STOP on
BEGIN;
SELECT count FROM truncate_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=truncate_test.ppbl', 'TYPE=CSV', 'LIMIT=250', 'PARALLEL_WORKERS=2', 'TRUNCATE=YES']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/sample-input.data',
    'OUTPUT=truncate_test.upstream', 'TYPE=CSV', 'LIMIT=250', 'WRITER=DIRECT', 'TRUNCATE=YES']);
PREPARE TRANSACTION 'prepared_crash';
