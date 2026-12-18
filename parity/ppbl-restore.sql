-- Undo ppbl-swap.sql: pgbulkload.pg_bulkload(text[]) is pg_bulkload's own
-- function again, so a baseline run in the same database measures pg_bulkload.
DO $$ BEGIN
  IF to_regprocedure('pgbulkload.pg_bulkload(text[])') IS NOT NULL THEN
    EXECUTE $f$CREATE OR REPLACE FUNCTION pgbulkload.pg_bulkload(
        IN options text[], OUT skip bigint, OUT count bigint, OUT parse_errors bigint,
        OUT duplicate_new bigint, OUT duplicate_old bigint,
        OUT system_time float8, OUT user_time float8, OUT duration float8)
      AS '$libdir/pg_bulkload', 'pg_bulkload' LANGUAGE C VOLATILE STRICT$f$;
  END IF;
END $$;
