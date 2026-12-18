-- The server function pg_bulkload's CLI calls, pgbulkload.pg_bulkload(text[]),
-- becomes ppbl_load.  Only when the extension exists: a test may call the CLI
-- before CREATE EXTENSION and expect that failure.
DO $$ BEGIN
  IF to_regprocedure('pgbulkload.pg_bulkload(text[])') IS NOT NULL THEN
    EXECUTE $f$CREATE OR REPLACE FUNCTION pgbulkload.pg_bulkload(
        IN options text[], OUT skip bigint, OUT count bigint, OUT parse_errors bigint,
        OUT duplicate_new bigint, OUT duplicate_old bigint,
        OUT system_time float8, OUT user_time float8, OUT duration float8)
      AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT$f$;
  END IF;
END $$;
