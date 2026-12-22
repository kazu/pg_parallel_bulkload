-- Product ppbl.load path for the queue's quoted OUTPUT relation resolution.
\set ON_ERROR_STOP on
\if :{?loader}
\else
\set loader ppbl.load
\endif
SET statement_timeout = '30s';
SET lock_timeout = '5s';
\if :{?legacy}
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
\endif
CREATE EXTENSION IF NOT EXISTS ppbl;
DROP SCHEMA IF EXISTS "Queue Case" CASCADE;
DROP SCHEMA IF EXISTS queue_schema_contract CASCADE;
CREATE SCHEMA "Queue Case";
CREATE SCHEMA queue_schema_contract;
DROP TABLE IF EXISTS public."MiX""ed";
CREATE TABLE "Queue Case"."MiX""ed" (id integer, label text);
CREATE TABLE public."MiX""ed" (LIKE "Queue Case"."MiX""ed");
CREATE FUNCTION queue_schema_contract.rows()
RETURNS SETOF "Queue Case"."MiX""ed" LANGUAGE sql AS $$
  VALUES (1, 'one'), (2, 'two')
$$;
SET search_path = public;
SELECT pg_backend_pid() AS queue_schema_backend_pid \gset
CREATE TEMP TABLE queue_schema_result AS SELECT count FROM :loader(ARRAY[
  'INPUT=queue_schema_contract.rows()',
  'OUTPUT="Queue Case"."MiX""ed"', 'TYPE=FUNCTION',
  'WRITER=BUFFERED', 'MULTI_PROCESS=YES', 'TRUNCATE=NO']);
DO $$ DECLARE loaded bigint; BEGIN
  SELECT count INTO loaded FROM queue_schema_result;
  IF loaded IS DISTINCT FROM 2
     OR EXISTS (SELECT * FROM (VALUES (1, 'one'), (2, 'two')) v(id, label)
                EXCEPT ALL SELECT * FROM "Queue Case"."MiX""ed")
     OR EXISTS (SELECT * FROM "Queue Case"."MiX""ed"
                EXCEPT ALL SELECT * FROM (VALUES (1, 'one'), (2, 'two')) v(id, label))
     OR (SELECT count(*) FROM public."MiX""ed") <> 0 THEN
    RAISE EXCEPTION 'MULTI_PROCESS selected wrong quoted OUTPUT or changed rows';
  END IF;
END $$;
SELECT pg_backend_pid() = :queue_schema_backend_pid AS queue_schema_backend_alive \gset
\if :queue_schema_backend_alive
\else
\echo MULTI_PROCESS quoted OUTPUT killed the caller backend
SELECT 1 / 0;
\endif
