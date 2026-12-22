\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
DROP FUNCTION IF EXISTS probe_buffered_writer(regclass, text);
CREATE OR REPLACE FUNCTION probe_buffered_writer(regclass, text)
RETURNS TABLE(stage text, seconds float8, cgroup_cpu_seconds float8,
              backend_cpu_seconds float8,
              num_dup_new bigint, num_dup_old bigint)
AS '$libdir/ppbl', 'probe_buffered_writer' LANGUAGE C STRICT;
CREATE SCHEMA IF NOT EXISTS writer_probe;
DROP TABLE IF EXISTS writer_probe.target;
DROP TABLE IF EXISTS writer_probe.source;
DROP TABLE IF EXISTS writer_probe.expected;
CREATE TABLE writer_probe.source (
    id integer,
    observed_at timestamp,
    label text,
    bucket integer
);
CREATE TABLE writer_probe.target (LIKE writer_probe.source);
CREATE TABLE writer_probe.expected (LIKE writer_probe.source);
INSERT INTO writer_probe.source
SELECT n,
       TIMESTAMP '2020-01-01' + n * INTERVAL '1 second',
       'row-' || n::text,
       n % 17
FROM generate_series(1, 4000) AS g(n);
INSERT INTO writer_probe.target
SELECT n,
       TIMESTAMP '2019-01-01' + n * INTERVAL '1 second',
       'existing-' || n::text,
       n % 17
FROM generate_series(10001, 10200) AS g(n);
INSERT INTO writer_probe.expected TABLE writer_probe.target;
INSERT INTO writer_probe.expected TABLE writer_probe.source;
CREATE UNIQUE INDEX writer_probe_target_id ON writer_probe.target (id);
CREATE INDEX writer_probe_target_time ON writer_probe.target (observed_at);
CREATE INDEX writer_probe_target_bucket ON writer_probe.target (bucket, id);
