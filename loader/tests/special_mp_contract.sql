-- Independent, untimed oracle for MULTI_PROCESS's transaction boundary.
-- Supply loader=pgbulkload.pg_bulkload for PG18 legacy, loader=ppbl.load for
-- PG18 Rust. PG18.6 C oracle: YES commits in a separate backend; NO does not.
\set ON_ERROR_STOP on
SET statement_timeout = '30s';
SET lock_timeout = '5s';
\if :{?legacy}
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
\endif
CREATE EXTENSION IF NOT EXISTS ppbl;
DROP SCHEMA IF EXISTS mp_contract CASCADE;
CREATE SCHEMA mp_contract;
CREATE TABLE mp_contract.yes_target (id integer PRIMARY KEY, label text);
CREATE TABLE mp_contract.no_target (LIKE mp_contract.yes_target INCLUDING ALL);
INSERT INTO mp_contract.yes_target VALUES (0, 'seed');
INSERT INTO mp_contract.no_target VALUES (0, 'seed');
CREATE FUNCTION mp_contract.yes_rows() RETURNS SETOF mp_contract.yes_target
LANGUAGE sql AS $$ VALUES (1, 'one'), (2, 'two') $$;
CREATE FUNCTION mp_contract.no_rows() RETURNS SETOF mp_contract.no_target
LANGUAGE sql AS $$ VALUES (1, 'one'), (2, 'two') $$;
SELECT pg_backend_pid() AS caller_pid \gset

BEGIN;
SELECT count AS yes_loaded FROM :loader(ARRAY[
  'INPUT=mp_contract.yes_rows()', 'OUTPUT=mp_contract.yes_target',
  'TYPE=FUNCTION', 'WRITER=BUFFERED', 'MULTI_PROCESS=YES', 'TRUNCATE=NO']);
SELECT count(*) AS yes_inside FROM mp_contract.yes_target;
DO $$ BEGIN
  IF (SELECT array_agg(id ORDER BY id) FROM mp_contract.yes_target)
     IS DISTINCT FROM ARRAY[0, 1, 2] THEN
    RAISE EXCEPTION 'MULTI_PROCESS=YES did not expose seed and both loaded rows';
  END IF;
END $$;
ROLLBACK;
SELECT count(*) AS yes_after_rollback,
       min(id) AS yes_min_id, max(id) AS yes_max_id
FROM mp_contract.yes_target;
DO $$ BEGIN
  IF (SELECT array_agg(id ORDER BY id) FROM mp_contract.yes_target)
     IS DISTINCT FROM ARRAY[0, 1, 2] THEN
    RAISE EXCEPTION 'MULTI_PROCESS=YES did not commit outside caller transaction';
  END IF;
END $$;

BEGIN;
SELECT count AS no_loaded FROM :loader(ARRAY[
  'INPUT=mp_contract.no_rows()', 'OUTPUT=mp_contract.no_target',
  'TYPE=FUNCTION', 'WRITER=BUFFERED', 'MULTI_PROCESS=NO', 'TRUNCATE=NO']);
SELECT count(*) AS no_inside FROM mp_contract.no_target;
DO $$ BEGIN
  IF (SELECT array_agg(id ORDER BY id) FROM mp_contract.no_target)
     IS DISTINCT FROM ARRAY[0, 1, 2] THEN
    RAISE EXCEPTION 'MULTI_PROCESS=NO did not load both rows in caller transaction';
  END IF;
END $$;
ROLLBACK;
SELECT count(*) AS no_after_rollback,
       min(id) AS no_min_id, max(id) AS no_max_id
FROM mp_contract.no_target;
DO $$ BEGIN
  IF (SELECT array_agg(id ORDER BY id) FROM mp_contract.no_target)
     IS DISTINCT FROM ARRAY[0] THEN
    RAISE EXCEPTION 'MULTI_PROCESS=NO survived caller rollback';
  END IF;
END $$;
SELECT pg_backend_pid() = :caller_pid AS same_caller_backend \gset
\if :same_caller_backend
\else
\echo MULTI_PROCESS changed caller backend
SELECT 1 / 0;
\endif
