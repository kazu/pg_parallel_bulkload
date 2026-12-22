\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
\ir ../writer/empty_setup.sql
DROP FUNCTION IF EXISTS probe_direct_writer_empty(text, integer);
CREATE FUNCTION probe_direct_writer_empty(text, integer)
RETURNS TABLE(stage text, seconds float8, cgroup_cpu_seconds float8,
              backend_cpu_seconds float8, repeats bigint)
AS '$libdir/ppbl', 'probe_direct_writer_empty' LANGUAGE C STRICT;
