-- Local benchmark only: already-placed heap tuples -> sorted index runs.
-- Invoke with -v table=<fixture> -v records=<records per run>.
\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION pg_temp.index_runs(regclass, integer)
RETURNS TABLE (rows bigint, seconds float8, cores_busy float8,
               spool_seconds float8, sort_seconds float8, write_seconds float8,
               run_bytes bigint)
AS '$libdir/ppbl', 'probe_index_runs' LANGUAGE C STRICT;
SELECT * FROM pg_temp.index_runs(:'table'::regclass, :records);
