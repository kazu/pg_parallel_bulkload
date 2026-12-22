-- Untimed product regression for an ERROR raised inside a VOLATILE FILTER.
-- The row is rejected at PARSE_ERRORS=0; PostgreSQL must keep this backend.
\set ON_ERROR_STOP on
SET statement_timeout = '30s';
\! rm -f /tmp/ppbl-filter-subtransaction.csv /tmp/ppbl-filter-subtransaction.csv.seek.zst
DROP SCHEMA IF EXISTS filter_subtransaction CASCADE;
CREATE SCHEMA filter_subtransaction;
CREATE TABLE filter_subtransaction.target (id integer, label text);
CREATE FUNCTION filter_subtransaction.fail_at_three(row_id integer, label text)
RETURNS filter_subtransaction.target LANGUAGE plpgsql VOLATILE AS $$
BEGIN
  IF row_id = 3 THEN
    PERFORM 1 / (row_id - 3);
  END IF;
  RETURN ROW(row_id, label)::filter_subtransaction.target;
END $$;
COPY (SELECT id, 'item-' || id FROM generate_series(1, 10) id)
TO '/tmp/ppbl-filter-subtransaction.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 4096 /tmp/ppbl-filter-subtransaction.csv
SELECT pg_backend_pid() AS filter_backend_pid \gset
DO $$ DECLARE workers integer; loaded bigint; rejected bigint; BEGIN
  FOREACH workers IN ARRAY ARRAY[1, 4] LOOP
    TRUNCATE filter_subtransaction.target;
    SELECT count, parse_errors INTO loaded, rejected FROM ppbl.load(ARRAY[
      'INPUT=/tmp/ppbl-filter-subtransaction.csv.seek.zst',
      'OUTPUT=filter_subtransaction.target', 'TYPE=CSV', 'WRITER=DIRECT',
      'FILTER=filter_subtransaction.fail_at_three(integer,text)',
      'PARSE_ERRORS=0', 'PARALLEL_WORKERS=' || workers, 'BATCH_BYTES=1024']);
    IF loaded IS DISTINCT FROM 2 OR rejected IS DISTINCT FROM 1
       OR (SELECT array_agg(id ORDER BY id) FROM filter_subtransaction.target)
          IS DISTINCT FROM ARRAY[1, 2]::integer[] THEN
      RAISE EXCEPTION 'FILTER division-by-zero contract failed for % workers: loaded %, rejected %',
        workers, loaded, rejected;
    END IF;
  END LOOP;
END $$;
SELECT pg_backend_pid() = :filter_backend_pid AS filter_backend_alive \gset
\if :filter_backend_alive
\else
\echo FILTER division-by-zero replaced or killed the backend
SELECT 1 / 0;
\endif
