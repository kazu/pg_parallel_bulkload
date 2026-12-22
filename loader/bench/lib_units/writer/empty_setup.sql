\set ON_ERROR_STOP on
CREATE SCHEMA IF NOT EXISTS writer_probe;
DROP TABLE IF EXISTS writer_probe.empty_target;
CREATE TABLE writer_probe.empty_target (
    id integer,
    observed_at timestamp,
    label text,
    bucket integer
);
CREATE UNIQUE INDEX writer_probe_empty_id ON writer_probe.empty_target (id);
CREATE INDEX writer_probe_empty_time ON writer_probe.empty_target (observed_at);
CREATE INDEX writer_probe_empty_bucket ON writer_probe.empty_target (bucket, id);
DROP FUNCTION IF EXISTS probe_buffered_writer_empty(text, integer);
CREATE OR REPLACE FUNCTION probe_buffered_writer_empty(text, integer)
RETURNS TABLE(stage text, seconds float8, cgroup_cpu_seconds float8,
              backend_cpu_seconds float8, repeats bigint)
AS '$libdir/ppbl', 'probe_buffered_writer_empty' LANGUAGE C STRICT;
