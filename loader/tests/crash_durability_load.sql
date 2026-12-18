\set ON_ERROR_STOP on
BEGIN;
SELECT count FROM durability_probe.load(ARRAY['INPUT=/bench-data/durability.csv.seek.zst',
 'OUTPUT=durability_probe.base', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT count FROM durability_probe.load(ARRAY['INPUT=/bench-data/durability.csv.seek.zst',
 'OUTPUT=durability_probe.large', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/durability.csv',
 'OUTPUT=durability_probe.upstream', 'TYPE=CSV', 'WRITER=DIRECT']);
ROLLBACK;
VACUUM durability_probe.base;
VACUUM durability_probe.large;
VACUUM durability_probe.upstream;
BEGIN;
-- base: fewer pages than the WAL since the checkpoint, logged without a scan
SELECT count FROM durability_probe.load(ARRAY['INPUT=/bench-data/durability.csv.seek.zst',
 'OUTPUT=durability_probe.base', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
-- untouched and large: more pages than that WAL, which the load reads; only
-- large, truncated since the checkpoint, gets its pages logged
SELECT pg_current_wal_insert_lsn() AS lsn,
       pg_wal_lsn_diff(pg_current_wal_insert_lsn(), redo_lsn) AS since_redo
FROM pg_control_checkpoint() \gset
\echo wal_since_redo=:since_redo
SELECT count FROM durability_probe.load(ARRAY['INPUT=/bench-data/durability_large.csv.seek.zst',
 'OUTPUT=durability_probe.untouched', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'lsn') AS untouched_wal,
       pg_current_wal_insert_lsn() AS lsn \gset
SELECT count FROM durability_probe.load(ARRAY['INPUT=/bench-data/durability_large.csv.seek.zst',
 'OUTPUT=durability_probe.large', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'lsn') AS large_wal \gset
\echo untouched_wal=:untouched_wal large_wal=:large_wal
SELECT :untouched_wal * 4 < :large_wal AS wal_ok \gset
\if :wal_ok
\else
\echo of the two large loads, only the one into the table truncated since the checkpoint should log its pages in full
SELECT 1 / 0;
\endif
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/bench-data/durability.csv',
 'OUTPUT=durability_probe.upstream', 'TYPE=CSV', 'WRITER=DIRECT']);
COMMIT;
