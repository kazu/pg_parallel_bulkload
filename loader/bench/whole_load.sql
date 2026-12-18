-- Whole-load comparison on the same entry and exit (CSV file -> committed
-- table, same T1 input, warm page cache): pg_bulkload DIRECT through its SQL
-- function against ppbl's LoadCsvDirect with 1, 2, 4 and 8 workers, on a
-- table without indexes and on one with the T1 "indexes" shape (primary key
-- plus two B-trees).  Each case runs 3 times after TRUNCATE.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
DROP SCHEMA IF EXISTS whole CASCADE;
CREATE SCHEMA whole;
CREATE TABLE whole.plain (id bigint, observed_at timestamp, label text, bucket integer);
CREATE TABLE whole.indexed (id bigint PRIMARY KEY, observed_at timestamp NOT NULL, label text NOT NULL, bucket integer NOT NULL);
CREATE INDEX indexed_time ON whole.indexed (observed_at);
CREATE INDEX indexed_label ON whole.indexed (label);
CREATE FUNCTION whole.load(regclass, text, filter text, workers int, extent_blocks int, slots int, slot_bytes int,
                           max_parse_errors bigint DEFAULT 0)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;
CREATE TABLE whole.result (side text, tbl text, workers int, rep int, seconds float8, rows bigint);

\set path '/bench-data/csv-input.data'

CREATE FUNCTION whole.run_pgbulkload(tbl regclass, rep int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE t0 timestamptz; n bigint;
BEGIN
    EXECUTE format('TRUNCATE %s', tbl);
    t0 := clock_timestamp();
    SELECT count INTO n FROM pgbulkload.pg_bulkload(ARRAY[
        'INPUT=/bench-data/csv-input.data', 'OUTPUT=' || tbl::text, 'TYPE=CSV', 'WRITER=DIRECT']);
    INSERT INTO whole.result VALUES ('pg_bulkload', tbl::text, 1, rep,
        extract(epoch from clock_timestamp() - t0), n);
END $$;

CREATE FUNCTION whole.run_ppbl(tbl regclass, workers int, rep int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE t0 timestamptz; n bigint;
BEGIN
    EXECUTE format('TRUNCATE %s', tbl);
    t0 := clock_timestamp();
    SELECT rows INTO n FROM whole.load(tbl, '/bench-data/csv-input.seek.zst', NULL, workers, 1024, 4 * workers, 1048576);
    INSERT INTO whole.result VALUES ('ppbl', tbl::text, workers, rep,
        extract(epoch from clock_timestamp() - t0), n);
END $$;

SET statement_timeout = '600s';
-- warm up both paths once
SELECT whole.run_pgbulkload('whole.plain', -1);
SELECT whole.run_ppbl('whole.plain', 1, -1);
DELETE FROM whole.result WHERE rep < 0;

SELECT whole.run_pgbulkload('whole.plain', r) FROM generate_series(0, 2) r;
SELECT whole.run_ppbl('whole.plain', w, r) FROM unnest(ARRAY[1, 2, 4, 8]) w, generate_series(0, 2) r;
SELECT whole.run_pgbulkload('whole.indexed', r) FROM generate_series(0, 2) r;
SELECT whole.run_ppbl('whole.indexed', w, r) FROM unnest(ARRAY[1, 2, 4, 8]) w, generate_series(0, 2) r;

SELECT side, tbl, workers, count(*) AS runs, min(rows) AS rows,
       round(min(seconds)::numeric, 3) AS min_s, round(avg(seconds)::numeric, 3) AS avg_s,
       round(max(seconds)::numeric, 3) AS max_s
FROM whole.result GROUP BY side, tbl, workers ORDER BY tbl, side, workers;

-- same contents after the last ppbl load?
SELECT count(*) AS indexed_rows FROM whole.indexed;
SELECT count(*) AS heapam_problems FROM verify_heapam('whole.indexed');
SELECT c.relname,
       (SELECT count(*) FROM bt_index_parent_check(c.oid, heapallindexed => true, rootdescend => true)) AS parent_check
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
WHERE i.indrelid = 'whole.indexed'::regclass ORDER BY c.relname;
