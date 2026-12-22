\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE EXTENSION IF NOT EXISTS ppbl;
DROP FUNCTION IF EXISTS probe_parallel_buffered_writer(regclass, text);
CREATE OR REPLACE FUNCTION probe_parallel_buffered_writer(regclass, text)
RETURNS TABLE(stage text, seconds float8, cpu_seconds float8,
              num_dup_new bigint, num_dup_old bigint,
              backend_cpu_seconds float8)
AS '$libdir/ppbl', 'probe_parallel_buffered_writer' LANGUAGE C STRICT;
CREATE SCHEMA IF NOT EXISTS queue_probe;
DROP TABLE IF EXISTS queue_probe.target;
DROP TABLE IF EXISTS queue_probe.source;
CREATE TABLE queue_probe.source (id integer, label text, bucket integer);
CREATE TABLE queue_probe.target (LIKE queue_probe.source);
INSERT INTO queue_probe.source
SELECT n, 'row-' || n::text, n % 17
FROM generate_series(1, 300000) AS g(n);
CREATE UNIQUE INDEX queue_probe_target_id ON queue_probe.target (id);
CREATE INDEX queue_probe_target_bucket ON queue_probe.target (bucket, id);
CREATE INDEX queue_probe_target_label ON queue_probe.target (label);
