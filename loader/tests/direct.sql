-- Probe for loader/src/load.rs and loader/src/direct.rs: N workers write
-- heap pages of the same table directly.  Rows carry the leader's XID, so
-- they must be invisible after ROLLBACK and visible after COMMIT, identical
-- to COPY of the same file, and verify_heapam must find nothing wrong.
-- Then the FILTER placement: a PARALLEL SAFE function runs in the workers,
-- a VOLATILE one in the leader once per row and in input order.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
-- parallel query would add dynamic shared memory of its own to the counts below
SET max_parallel_workers_per_gather = 0;
CREATE TEMP TABLE shm_at_start AS SELECT count(*) AS n FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'PostgreSQL.%';
DROP SCHEMA IF EXISTS direct CASCADE;
CREATE SCHEMA direct;
CREATE TABLE direct.sample (id bigint, observed_at timestamp, label text, bucket integer);
CREATE TABLE direct.reference (LIKE direct.sample);
CREATE FUNCTION direct.load(regclass, text, filter text, workers int, extent_blocks int, slots int, slot_bytes int,
                            max_parse_errors bigint DEFAULT 0)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;

\set path '/bench-data/sample-input.seek.zst'
\set plain '/bench-data/sample-input.data'
COPY direct.reference FROM :'plain' WITH (FORMAT csv);

BEGIN;
SET LOCAL statement_timeout = '120s';
SELECT * FROM direct.load('direct.sample', :'path', NULL, 4, 64, 16, 1048576);
SELECT count(*) AS visible_inside_transaction FROM direct.sample;
ROLLBACK;
SELECT count(*) AS visible_after_rollback FROM direct.sample;
SELECT pg_relation_size('direct.sample') / 8192 AS blocks_after_rollback;

BEGIN;
SET LOCAL statement_timeout = '120s';
SELECT * FROM direct.load('direct.sample', :'path', NULL, 4, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS visible_after_commit,
       (SELECT count(*) FROM direct.reference) AS reference_rows
FROM direct.sample;
SELECT (SELECT count(*) FROM (SELECT * FROM direct.sample EXCEPT ALL SELECT * FROM direct.reference) d) AS extra_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.sample) d) AS missing_rows;
SELECT count(*) AS heapam_problems FROM verify_heapam('direct.sample');
SELECT pg_relation_size('direct.sample') / 8192 AS blocks_after_commit;

-- TRUNCATE in the same transaction gives the table a relfilenumber the
-- workers' own relcache cannot see; the writer must use the leader's
BEGIN;
SET LOCAL statement_timeout = '120s';
TRUNCATE direct.sample;
SELECT * FROM direct.load('direct.sample', :'path', NULL, 4, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS rows_after_truncate_and_load FROM direct.sample;
SELECT count(*) AS heapam_problems_after_truncate FROM verify_heapam('direct.sample');

-- PARALLEL SAFE filter: evaluated in the workers, leader_filter_rows = 0
CREATE TABLE direct.filtered (LIKE direct.sample);
CREATE FUNCTION direct.upper_label(bigint, timestamp, text, integer) RETURNS direct.filtered
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS 'SELECT $1, $2, upper($3), $4';
BEGIN;
SET LOCAL statement_timeout = '120s';
SELECT * FROM direct.load('direct.filtered', :'path', 'direct.upper_label(bigint,timestamp,text,integer)', 4, 64, 16, 1048576);
COMMIT;
SELECT (SELECT count(*) FROM (SELECT * FROM direct.filtered EXCEPT ALL SELECT id, observed_at, upper(label), bucket FROM direct.reference) d) AS safe_extra_rows,
       (SELECT count(*) FROM (SELECT id, observed_at, upper(label), bucket FROM direct.reference EXCEPT ALL SELECT * FROM direct.filtered) d) AS safe_missing_rows;

-- VOLATILE filter with side effects: evaluated in the leader, once per row,
-- in input order (nextval order = file order of id)
CREATE TABLE direct.logged (LIKE direct.sample);
CREATE SEQUENCE direct.seq;
CREATE TABLE direct.log (seq bigint, id bigint);
CREATE FUNCTION direct.log_row(bigint, timestamp, text, integer) RETURNS direct.logged
LANGUAGE sql VOLATILE AS $$
INSERT INTO direct.log VALUES (nextval('direct.seq'), $1);
SELECT ($1, $2, $3, $4)::direct.logged;
$$;
BEGIN;
SET LOCAL statement_timeout = '300s';
SELECT * FROM direct.load('direct.logged', :'path', 'direct.log_row(bigint,timestamp,text,integer)', 4, 64, 16, 1048576);
COMMIT;
SELECT (SELECT count(*) FROM direct.log) AS log_rows,
       (SELECT last_value FROM direct.seq) AS sequence_value,
       (SELECT count(*) FROM (SELECT * FROM direct.logged EXCEPT ALL SELECT * FROM direct.reference) d) AS unsafe_extra_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.logged) d) AS unsafe_missing_rows,
       (SELECT array_agg(id ORDER BY seq) FROM direct.log) = (SELECT array_agg(id ORDER BY ctid) FROM direct.reference) AS side_effects_in_input_order;
-- indexes: entries spooled by the workers, B-trees built by the leader from
-- the shared tapes, a hash index rebuilt with reindex_index
CREATE TABLE direct.indexed (LIKE direct.sample);
CREATE UNIQUE INDEX indexed_id ON direct.indexed (id);
CREATE INDEX indexed_time ON direct.indexed (observed_at);
CREATE INDEX indexed_upper ON direct.indexed (upper(label));
CREATE INDEX indexed_partial ON direct.indexed (bucket) WHERE bucket % 2 = 0;
CREATE INDEX indexed_hash ON direct.indexed USING hash (label);
BEGIN;
SET LOCAL statement_timeout = '300s';
SELECT * FROM direct.load('direct.indexed', :'path', NULL, 4, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS indexed_rows FROM direct.indexed;
SELECT c.relname,
       (SELECT count(*) FROM bt_index_parent_check(c.oid, heapallindexed => true, rootdescend => true)) AS parent_check
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am a ON a.oid = c.relam
WHERE i.indrelid = 'direct.indexed'::regclass AND a.amname = 'btree'
ORDER BY c.relname;
-- an error that is not a parse error (a query cancel raised by the FILTER at
-- row 500) aborts the load; the reader thread, which is blocked on the full
-- 4-slot ring at that point, must be stopped before the transaction aborts,
-- so the next load in the same session still works.  Both the single-process
-- path and the worker path.
CREATE TABLE direct.bad (LIKE direct.sample);
CREATE FUNCTION direct.cancel_at_500(bigint, timestamp, text, integer) RETURNS direct.bad
LANGUAGE plpgsql PARALLEL SAFE AS $$
BEGIN
  IF $1 = 500 THEN RAISE EXCEPTION 'cancelled by the filter' USING ERRCODE = 'query_canceled'; END IF;
  RETURN ($1, $2, $3, $4);
END $$;
\set ON_ERROR_STOP off
BEGIN;
SELECT * FROM direct.load('direct.bad', :'path', 'direct.cancel_at_500(bigint,timestamp,text,integer)', 1, 64, 4, 1048576);
ROLLBACK;
BEGIN;
SELECT * FROM direct.load('direct.bad', :'path', 'direct.cancel_at_500(bigint,timestamp,text,integer)', 4, 64, 4, 1048576);
ROLLBACK;
\set ON_ERROR_STOP on
SELECT count(*) AS bad_rows_after_failed_loads FROM direct.bad;
SELECT (SELECT count(*) FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'PostgreSQL.%') - (SELECT n FROM shm_at_start) AS dsm_delta_after_cancel;
DO $$ BEGIN
  IF (SELECT count(*) FROM direct.bad) <> 0 THEN
    RAISE EXCEPTION 'a cancelled load must not leave rows';
  END IF;
  IF (SELECT count(*) FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'PostgreSQL.%') <>
     (SELECT n FROM shm_at_start) THEN
    RAISE EXCEPTION 'a cancelled load leaked a dynamic shared memory segment';
  END IF;
END $$;
BEGIN;
SELECT * FROM direct.load('direct.bad', :'path', NULL, 1, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS rows_after_recovery FROM direct.bad;
DO $$ BEGIN
  IF EXISTS (SELECT * FROM direct.bad EXCEPT ALL SELECT * FROM direct.reference)
     OR EXISTS (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.bad) THEN
    RAISE EXCEPTION 'load after cancelled workers differs from COPY';
  END IF;
END $$;

-- PARSE_ERRORS: rows that fail conversion are rejected and counted; beyond
-- the limit the reader stops and what was read so far is loaded (the rest of
-- the rejected row's slot is not).  Bad rows at 300, 500 and 700 of 1000.
COPY (SELECT format('%s,2026-01-01 00:00:00,row,%s',
                    CASE WHEN g IN (300, 500, 700) THEN 'x' ELSE g::text END, g % 7)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-bad.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-bad.csv
TRUNCATE direct.bad;
-- default 0: the first bad row stops the load; the 299 rows before it are kept
BEGIN;
SELECT rows, parse_errors FROM direct.load('direct.bad', '/tmp/direct-bad.csv.seek.zst', NULL, 1, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS parse_errors_0_rows, min(id) AS parse_errors_0_min, max(id) AS parse_errors_0_max FROM direct.bad;
TRUNCATE direct.bad;
-- 1: the second bad row (500) stops the load: 498 rows
BEGIN;
SELECT rows, parse_errors FROM direct.load('direct.bad', '/tmp/direct-bad.csv.seek.zst', NULL, 1, 64, 16, 1048576, 1);
COMMIT;
SELECT count(*) AS parse_errors_1_rows FROM direct.bad;
TRUNCATE direct.bad;
-- -1: every bad row is skipped, 997 rows; 4 workers over 4 KiB slots
BEGIN;
SELECT rows, parse_errors FROM direct.load('direct.bad', '/tmp/direct-bad.csv.seek.zst', NULL, 4, 64, 32, 4096, -1);
COMMIT;
SELECT count(*) AS parse_errors_all_rows FROM direct.bad;
TRUNCATE direct.bad;
-- 1 with 4 workers over 4 KiB slots: the cut is at slot granularity, so the
-- row count lies between the exact cut (498) and everything (997)
BEGIN;
SELECT rows BETWEEN 498 AND 997 AS rows_in_range, parse_errors BETWEEN 2 AND 3 AS errors_in_range
FROM direct.load('direct.bad', '/tmp/direct-bad.csv.seek.zst', NULL, 4, 64, 32, 4096, 1);
COMMIT;
TRUNCATE direct.bad;
-- a rejected row before a leader-evaluated FILTER keeps the request order
-- (the request spans the rejected record): 997 rows, 3 errors
CREATE FUNCTION direct.identity_row(bigint, timestamp, text, integer) RETURNS direct.bad
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, $3, $4';
BEGIN;
SELECT rows, parse_errors, leader_filter_rows FROM direct.load('direct.bad', '/tmp/direct-bad.csv.seek.zst', 'direct.identity_row(bigint,timestamp,text,integer)', 4, 64, 32, 4096, -1);
COMMIT;
SELECT count(*) AS leader_filter_rows_after_rejects FROM direct.bad;
TRUNCATE direct.bad;
-- a FILTER that runs in the leader rejects rows the same way: VOLATILE,
-- fails on id 500, -1 keeps the other 999 rows; 0 stops at the first failure
CREATE FUNCTION direct.fail_at_500(bigint, timestamp, text, integer) RETURNS direct.bad
LANGUAGE plpgsql VOLATILE AS $$
BEGIN
  IF $1 = 500 THEN RAISE EXCEPTION 'filter rejects %', $1; END IF;
  RETURN ($1, $2, $3, $4);
END $$;
COPY (SELECT format('%s,2026-01-01 00:00:00,row,%s', g, g % 7) FROM generate_series(1, 1000) g) TO '/tmp/direct-good.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-good.csv
BEGIN;
SELECT rows, parse_errors, leader_filter_rows FROM direct.load('direct.bad', '/tmp/direct-good.csv.seek.zst', 'direct.fail_at_500(bigint,timestamp,text,integer)', 4, 64, 32, 4096, -1);
COMMIT;
SELECT count(*) AS leader_reject_rows, count(*) FILTER (WHERE id = 500) AS leader_reject_row_500 FROM direct.bad;
TRUNCATE direct.bad;
BEGIN;
SELECT rows < 1000 AS leader_stop_rows_cut, parse_errors FROM direct.load('direct.bad', '/tmp/direct-good.csv.seek.zst', 'direct.fail_at_500(bigint,timestamp,text,integer)', 4, 64, 32, 4096);
COMMIT;
SELECT count(*) FILTER (WHERE id < 500) AS leader_stop_rows_before FROM direct.bad;
TRUNCATE direct.bad;
-- on the leader route the worker's checks reject too: a NOT NULL column and
-- a row with an empty (NULL) label, through the VOLATILE identity filter
CREATE TABLE direct.notnull (id bigint, observed_at timestamp, label text NOT NULL, bucket integer);
CREATE FUNCTION direct.identity_notnull(bigint, timestamp, text, integer) RETURNS direct.notnull
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, $3, $4';
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g, CASE WHEN g = 500 THEN '' ELSE 'row' END, g % 7)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-null.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-null.csv
BEGIN;
SELECT rows, parse_errors, leader_filter_rows FROM direct.load('direct.notnull', '/tmp/direct-null.csv.seek.zst', 'direct.identity_notnull(bigint,timestamp,text,integer)', 4, 64, 32, 4096, -1);
COMMIT;
SELECT count(*) AS notnull_rows, count(*) FILTER (WHERE id = 500) AS notnull_row_500 FROM direct.notnull;
-- after PARSE_ERRORS is exceeded, workers skip whole slots without a request
-- for their range; the leader must still answer the requests other workers
-- already hold, or they wait forever: a bad row early in 100,000 rows, 4 KiB
-- slots, 4 workers, VOLATILE FILTER, PARSE_ERRORS 0
COPY (SELECT format('%s,2026-01-01 00:00:00,row,%s', CASE WHEN g = 50 THEN 'x' ELSE g::text END, g % 7)
      FROM generate_series(1, 100000) g) TO '/tmp/direct-stop-early.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-stop-early.csv
BEGIN;
SET LOCAL statement_timeout = '120s';
SELECT rows < 100000 AS stop_early_cut, parse_errors AS stop_early_errors
FROM direct.load('direct.bad', '/tmp/direct-stop-early.csv.seek.zst', 'direct.identity_row(bigint,timestamp,text,integer)', 4, 64, 32, 4096);
COMMIT;
TRUNCATE direct.bad;
-- a slot whose rows are all rejected still sends its span to the leader
-- FILTER, otherwise the leader waits for that range forever: only row 1 is
-- good, every other row fails conversion, over 4 KiB slots
COPY (SELECT format('%s,2026-01-01 00:00:00,row,%s', CASE WHEN g = 1 THEN '1' ELSE 'x' END, g % 7)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-allbad.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-allbad.csv
BEGIN;
SELECT rows, parse_errors, leader_filter_rows FROM direct.load('direct.bad', '/tmp/direct-allbad.csv.seek.zst', 'direct.identity_row(bigint,timestamp,text,integer)', 4, 64, 32, 4096, -1);
COMMIT;
TRUNCATE direct.bad;
-- a quote left open until the end of the input is a parse error, as in
-- pg_bulkload, not an abort: 10 good rows and an unterminated last row
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g, CASE WHEN g = 11 THEN '"open' ELSE 'row' END, g % 7)
      FROM generate_series(1, 11) g) TO '/tmp/direct-openquote.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-openquote.csv
BEGIN;
SELECT rows, parse_errors FROM direct.load('direct.bad', '/tmp/direct-openquote.csv.seek.zst', NULL, 1, 64, 16, 1048576, -1);
COMMIT;
SELECT count(*) AS open_quote_rows FROM direct.bad;

-- quotes, escaped quotes, CR LF and lone CR endings and a last record without
-- newline (no line end inside quotes: the seek.zst input's premise), compared
-- with pg_bulkload's own CSV parser on the file
CREATE TABLE direct.edge (id integer, label text);
CREATE TABLE direct.edge_ref (LIKE direct.edge);
DO $$ DECLARE o oid; BEGIN
  o := lo_from_bytea(0, convert_to(E'1,"a,b"\n2,"he said ""hi"""\r\n3,plain\r4,"c,d"\n5,last', 'UTF8'));
  PERFORM lo_export(o, '/tmp/direct-edge.csv');
  PERFORM lo_unlink(o);
END $$;
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-edge.csv
SELECT count AS edge_ref_rows FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-edge.csv', 'OUTPUT=direct.edge_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
BEGIN;
SELECT rows FROM direct.load('direct.edge', '/tmp/direct-edge.csv.seek.zst', NULL, 4, 64, 8, 64);
COMMIT;
SELECT (SELECT count(*) FROM direct.edge) AS edge_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.edge EXCEPT ALL SELECT * FROM direct.edge_ref) d) AS edge_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.edge_ref EXCEPT ALL SELECT * FROM direct.edge) d) AS ref_minus_edge;
-- Empty compressed input is an open error, before either path changes the table.
DO $$ DECLARE o oid; BEGIN
  o := lo_from_bytea(0, ''::bytea);
  PERFORM lo_export(o, '/tmp/direct-empty.csv');
  PERFORM lo_unlink(o);
END $$;
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-empty.csv
DO $$
DECLARE workers integer;
BEGIN
  FOREACH workers IN ARRAY ARRAY[1,4] LOOP
    BEGIN
      PERFORM * FROM direct.load('direct.edge', '/tmp/direct-empty.csv.seek.zst', NULL, workers, 64, 16, 1048576);
      RAISE EXCEPTION 'empty input unexpectedly succeeded';
    EXCEPTION WHEN SQLSTATE '22000' THEN
      IF SQLERRM NOT LIKE '%no record ends in frame 0%' THEN RAISE; END IF;
    END;
  END LOOP;
END $$;
SELECT count(*) AS edge_rows_after_empty FROM direct.edge;
SELECT (SELECT count(*) FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'PostgreSQL.%') - (SELECT n FROM shm_at_start) AS dsm_delta_after_edge;

-- a record longer than a slot travels in a segment of its own: one 3,000-byte
-- label among 1,000 rows through 1 KiB slots, in both paths, equal to COPY
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g, CASE WHEN g = 500 THEN repeat('x', 3000) ELSE 'row' END, g % 7)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-long.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-long.csv
CREATE TABLE direct.long_ref (LIKE direct.sample);
COPY direct.long_ref FROM '/tmp/direct-long.csv' WITH (FORMAT csv);
CREATE TABLE direct.long (LIKE direct.sample);
BEGIN;
SELECT rows AS long_rows_single FROM direct.load('direct.long', '/tmp/direct-long.csv.seek.zst', NULL, 1, 64, 8, 1024);
COMMIT;
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS long_minus_ref_single,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_long_single;
TRUNCATE direct.long;
BEGIN;
SELECT rows AS long_rows_workers FROM direct.load('direct.long', '/tmp/direct-long.csv.seek.zst', NULL, 4, 64, 8, 1024);
COMMIT;
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS long_minus_ref_workers,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_long_workers;
-- a row wider than a page goes to the TOAST table, written by the worker that
-- holds the row (notes/T4.md 7.2): a 16 MB value (compressed, external) in a
-- record of its own segment, and 20 KB of incompressible text inside a slot.
-- Equal to COPY of the same files; the chunks vanish with a ROLLBACK, since
-- they carry the leader's XID; the TOAST table and its index pass amcheck.
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g, CASE WHEN g = 3 THEN repeat('x', 16 * 1024 * 1024) ELSE 'row' END, g % 7)
      FROM generate_series(1, 5) g) TO '/tmp/direct-huge.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-huge.csv
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g,
                    CASE WHEN g % 2 = 1 THEN (SELECT string_agg(md5((g * 1000 + i)::text), '') FROM generate_series(1, 640) i) ELSE 'row' END, g % 7)
      FROM generate_series(1, 5) g) TO '/tmp/direct-big.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-big.csv
TRUNCATE direct.long, direct.long_ref;
COPY direct.long_ref FROM '/tmp/direct-huge.csv' WITH (FORMAT csv);
COPY direct.long_ref FROM '/tmp/direct-big.csv' WITH (FORMAT csv);
SELECT reltoastrelid::regclass::text AS long_toast FROM pg_class WHERE oid = 'direct.long'::regclass \gset
SELECT reltoastrelid::regclass::text AS long_ref_toast FROM pg_class WHERE oid = 'direct.long_ref'::regclass \gset
BEGIN;
SELECT rows AS huge_rows_rolled_back FROM direct.load('direct.long', '/tmp/direct-huge.csv.seek.zst', NULL, 4, 64, 8, 1024);
SELECT count(*) AS toast_chunks_in_transaction FROM :long_toast;
ROLLBACK;
SELECT count(*) AS toast_chunks_after_rollback FROM :long_toast;
BEGIN;
SELECT rows AS huge_rows_workers FROM direct.load('direct.long', '/tmp/direct-huge.csv.seek.zst', NULL, 4, 64, 8, 1024);
SELECT rows AS big_rows_single FROM direct.load('direct.long', '/tmp/direct-big.csv.seek.zst', NULL, 1, 64, 8, 1048576);
COMMIT;
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS toast_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_toast;
SELECT (SELECT count(*) FROM :long_toast) AS toast_chunks, (SELECT count(*) FROM :long_ref_toast) AS copy_toast_chunks;
SELECT count(*) AS toast_heapam_problems FROM verify_heapam(:'long_toast');
SELECT (SELECT count(*) FROM bt_index_parent_check(indexrelid, heapallindexed => true, rootdescend => true)) AS toast_index_check
  FROM pg_index WHERE indrelid = :'long_toast'::regclass;
SELECT count(*) AS leftover_loadstatus_after_toast FROM pg_ls_dir('pg_bulkload') AS f WHERE f LIKE '%.loadstatus';
-- a row longer than the exchange area (two batches) travels in a DSM segment of
-- its own: the 20 KB rows of direct-big.csv with 4 KiB batches, as a BUFFERED
-- row, as a leader FILTER's argument and result, and (below) as a rejected row's
-- input bytes; the rows are pg_bulkload's.  pg_bulkload's CSV parser ends the
-- load at a record longer than its 16 MiB buffer (parser_csv.c MAX_BUF_LEN), so
-- the 16 MiB row is compared to COPY's instead.
-- the option-array entry, ppbl.load (here and below)
DROP SCHEMA IF EXISTS ppbl CASCADE;
CREATE SCHEMA ppbl;
CREATE FUNCTION ppbl.load(IN options text[], OUT skip bigint, OUT count bigint, OUT parse_errors bigint,
                          OUT duplicate_new bigint, OUT duplicate_old bigint,
                          OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
CREATE FUNCTION direct.identity_long(bigint, timestamp, text, integer) RETURNS direct.long
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, $3, $4';
CREATE FUNCTION direct.identity_long_ref(bigint, timestamp, text, integer) RETURNS direct.long_ref
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, $3, $4';
TRUNCATE direct.long, direct.long_ref;
SELECT count AS pgb_big_buffered_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-big.csv', 'OUTPUT=direct.long_ref', 'TYPE=CSV', 'WRITER=BUFFERED']);
SELECT count AS ppbl_big_buffered_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-big.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS big_buffered_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_big_buffered;
TRUNCATE direct.long, direct.long_ref;
SELECT count AS pgb_big_filter_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-big.csv', 'OUTPUT=direct.long_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.identity_long_ref(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_big_filter_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-big.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.identity_long(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS big_filter_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_big_filter;
TRUNCATE direct.long, direct.long_ref;
-- a leader FILTER with more arguments than the table has columns: the
-- workers' parser makes the 4-argument tuples for a 3-column table
-- (pg_bulkload's TupleFormer holds the larger of the two counts)
CREATE TABLE direct.three (id bigint, label text, bucket integer);
CREATE TABLE direct.three_ref (LIKE direct.three);
CREATE FUNCTION direct.drop_time(bigint, timestamp, text, integer) RETURNS direct.three
LANGUAGE sql VOLATILE AS 'SELECT $1, $3, $4';
CREATE FUNCTION direct.drop_time_ref(bigint, timestamp, text, integer) RETURNS direct.three_ref
LANGUAGE sql VOLATILE AS 'SELECT $1, $3, $4';
SELECT count AS pgb_narrow_filter_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-big.csv', 'OUTPUT=direct.three_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.drop_time_ref(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_narrow_filter_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-big.csv.seek.zst', 'OUTPUT=direct.three', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.drop_time(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.three EXCEPT ALL SELECT * FROM direct.three_ref) d) AS narrow_filter_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.three_ref EXCEPT ALL SELECT * FROM direct.three) d) AS ref_minus_narrow_filter;
COPY direct.long_ref FROM '/tmp/direct-huge.csv' WITH (FORMAT csv);
SELECT count AS ppbl_huge_buffered_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-huge.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1048576']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS huge_buffered_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_huge_buffered;
TRUNCATE direct.long;
SELECT count AS ppbl_huge_filter_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-huge.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.identity_long(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1048576']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS huge_filter_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_huge_filter;
SELECT count(*) AS leftover_loadstatus_after_huge FROM pg_ls_dir('pg_bulkload') AS f WHERE f LIKE '%.loadstatus';
-- a rejected 20 KB row (a bad bucket) with its input bytes for PARSE_BADFILE: from
-- a file here, from stdin below (stdin_big_same_badfile), where the bytes travel
-- with the request
COPY (SELECT format('%s,2026-01-01 00:00:00,%s,%s', g,
                    (SELECT string_agg(md5((g * 1000 + i)::text), '') FROM generate_series(1, 640) i),
                    CASE WHEN g = 3 THEN 'bad' ELSE (g % 7)::text END)
      FROM generate_series(1, 5) g) TO '/tmp/direct-big-bad.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-big-bad.csv
TRUNCATE direct.long, direct.long_ref;
SELECT count AS pgb_big_bad_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-big-bad.csv', 'OUTPUT=direct.long_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-big-bad-pgb.prs']);
SELECT count AS ppbl_big_bad_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-big-bad.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-big-bad-ppbl.prs', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT pg_read_file('/tmp/direct-big-bad-ppbl.prs') = pg_read_file('/tmp/direct-big-bad-pgb.prs') AS big_bad_same_badfile;
-- one slot of 1,000 short rows whose FILTER results are each longer than the
-- exchange area (128 KiB): one result segment per response, the rest of the
-- request answered in the next rounds, so the segments in existence stay
-- bounded; one segment per result ran out of the DSM slots (64 + 5 per backend)
CREATE FUNCTION direct.widen_long(bigint, timestamp, text, integer) RETURNS direct.long
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, repeat($3, 44000), $4';
CREATE FUNCTION direct.widen_long_ref(bigint, timestamp, text, integer) RETURNS direct.long_ref
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, repeat($3, 44000), $4';
COPY (SELECT format('%s,2026-01-01 00:00:00,row,%s', g, g % 7) FROM generate_series(1, 1000) g) TO '/tmp/direct-short.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-short.csv
TRUNCATE direct.long, direct.long_ref;
SELECT count AS pgb_widen_long_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-short.csv', 'OUTPUT=direct.long_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.widen_long_ref(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_widen_long_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-short.csv.seek.zst', 'OUTPUT=direct.long', 'TYPE=CSV', 'WRITER=DIRECT', 'FILTER=direct.widen_long(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=65536']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.long EXCEPT ALL SELECT * FROM direct.long_ref) d) AS widen_long_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.long_ref EXCEPT ALL SELECT * FROM direct.long) d) AS ref_minus_widen_long;
-- the same on the request side: the short rows make 200 KB tuples (char(n)
-- pads), all in one slot, through BUFFERED to the leader: one segment per
-- request, the rest of the slot in the next requests
CREATE TABLE direct.wide (id bigint, observed_at timestamp, label char(200000), bucket integer);
CREATE TABLE direct.wide_ref (LIKE direct.wide);
SELECT count AS pgb_wide_buffered_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-short.csv', 'OUTPUT=direct.wide_ref', 'TYPE=CSV', 'WRITER=BUFFERED']);
SELECT count AS ppbl_wide_buffered_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-short.csv.seek.zst', 'OUTPUT=direct.wide', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=65536']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.wide EXCEPT ALL SELECT * FROM direct.wide_ref) d) AS wide_buffered_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.wide_ref EXCEPT ALL SELECT * FROM direct.wide) d) AS ref_minus_wide_buffered;
-- a file that cannot be opened is an ERROR in both paths; the session goes on
\set ON_ERROR_STOP off
BEGIN;
SELECT rows FROM direct.load('direct.long', '/tmp/direct-missing.csv.seek.zst', NULL, 1, 64, 8, 1024);
ROLLBACK;
BEGIN;
SELECT rows FROM direct.load('direct.long', '/tmp/direct-missing.csv.seek.zst', NULL, 4, 64, 8, 1024);
ROLLBACK;
\set ON_ERROR_STOP on
SELECT count(*) AS long_rows_after_missing FROM direct.long;
SELECT count(*) AS leftover_loadstatus_after_missing FROM pg_ls_dir('pg_bulkload') AS f WHERE f LIKE '%.loadstatus';
-- the option-array entry: pg_bulkload's options, validated by libpgbulkload,
-- give the same rows and counts as pg_bulkload itself
CREATE TABLE direct.opt (LIKE direct.sample);
SELECT skip, count, parse_errors FROM ppbl.load(ARRAY['INPUT=' || :'path', 'OUTPUT=direct.opt', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt EXCEPT ALL SELECT * FROM direct.reference) d) AS opt_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.opt) d) AS ref_minus_opt;
-- TRUNCATE = YES empties the table first
SELECT count AS opt_truncate_count FROM ppbl.load(ARRAY['INPUT=' || :'path', 'OUTPUT=direct.opt', 'TRUNCATE=YES', 'PARALLEL_WORKERS=2']);
SELECT count(*) AS opt_rows_after_truncate FROM direct.opt;
-- DELIMITER, QUOTE, NULL, FORCE_NOT_NULL, SKIP and CHECK_CONSTRAINTS: the
-- same options to pg_bulkload and to ppbl load the same rows
COPY (SELECT g AS id, timestamp '2026-01-01 00:00:00' AS observed_at,
             CASE WHEN g % 100 = 0 THEN NULL ELSE 'r;' || g END AS label, g % 7 AS bucket
      FROM generate_series(1, 2000) g)
  TO '/tmp/direct-opt.csv' WITH (FORMAT csv, DELIMITER ';', QUOTE '''', NULL 'NA');
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-opt.csv
CREATE TABLE direct.opt_ref (LIKE direct.sample);
CREATE TABLE direct.opt_fmt (LIKE direct.sample);
SELECT skip AS pgb_skip, count AS pgb_count, parse_errors AS pgb_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-opt.csv', 'OUTPUT=direct.opt_ref', 'TYPE=CSV', 'WRITER=DIRECT',
                                  'DELIMITER=;', 'QUOTE=''', 'NULL=NA', 'FORCE_NOT_NULL=label', 'SKIP=3', 'CHECK_CONSTRAINTS=YES']);
SELECT skip AS ppbl_skip, count AS ppbl_count, parse_errors AS ppbl_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-opt.csv.seek.zst', 'OUTPUT=direct.opt_fmt', 'TYPE=CSV', 'WRITER=DIRECT',
                     'DELIMITER=;', 'QUOTE=''', 'NULL=NA', 'FORCE_NOT_NULL=label', 'SKIP=3', 'CHECK_CONSTRAINTS=YES', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM direct.opt_fmt) AS fmt_rows,
       (SELECT count(*) FROM direct.opt_fmt WHERE label = 'NA') AS fmt_force_not_null_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_fmt EXCEPT ALL SELECT * FROM direct.opt_ref) d) AS fmt_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_ref EXCEPT ALL SELECT * FROM direct.opt_fmt) d) AS ref_minus_fmt;
-- PARSE_ERRORS through the options, against pg_bulkload on the same bad file
CREATE TABLE direct.opt_bad (LIKE direct.sample);
CREATE TABLE direct.opt_bad_ref (LIKE direct.sample);
SELECT count AS pgb_bad_count, parse_errors AS pgb_bad_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1']);
SELECT count AS ppbl_bad_count, parse_errors AS ppbl_bad_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS bad_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_bad;
-- records short of a column, dense enough for the index build's sample to read
-- some (an index, no FILTER): rejected and counted like pg_bulkload's
COPY (SELECT CASE WHEN g % 3 = 0 THEN format('%s,2026-01-01 00:00:00,row', g)
                  ELSE format('%s,2026-01-01 00:00:00,row,%s', g, g % 7) END
      FROM generate_series(1, 1000) g) TO '/tmp/direct-short-row.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-short-row.csv
CREATE TABLE direct.short_row (LIKE direct.sample);
CREATE TABLE direct.short_row_ref (LIKE direct.sample);
CREATE INDEX short_row_id ON direct.short_row (id);
CREATE INDEX short_row_ref_id ON direct.short_row_ref (id);
SELECT count AS pgb_short_row_count, parse_errors AS pgb_short_row_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-short-row.csv', 'OUTPUT=direct.short_row_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1']);
SELECT count AS ppbl_short_row_count, parse_errors AS ppbl_short_row_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-short-row.csv.seek.zst', 'OUTPUT=direct.short_row', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.short_row EXCEPT ALL SELECT * FROM direct.short_row_ref) d) AS short_row_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.short_row_ref EXCEPT ALL SELECT * FROM direct.short_row) d) AS ref_minus_short_row;
-- 2,000 rows of 4 KB (8 MB, 8 frames) through 4 workers and an expression
-- index; a quoted field holds no line end, as the seek.zst input assumes
-- (its frames are cut at line ends); also the input that spills the sort
-- buffer below
CREATE TABLE direct.fake (LIKE direct.sample);
CREATE TABLE direct.fake_ref (LIKE direct.sample);
CREATE INDEX fake_inverse ON direct.fake ((1 / bucket));
CREATE INDEX fake_ref_inverse ON direct.fake_ref ((1 / bucket));
COPY (SELECT g, '2026-01-01 00:00:00'::timestamp,
             repeat('x', 3000) || repeat('y', 1000), 1 + g % 5
      FROM generate_series(1, 2000) g) TO '/tmp/direct-fake.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-fake.csv
SELECT count AS pgb_fake_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fake.csv', 'OUTPUT=direct.fake_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_fake_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fake.csv.seek.zst', 'OUTPUT=direct.fake', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.fake EXCEPT ALL SELECT * FROM direct.fake_ref) d) AS fake_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.fake_ref EXCEPT ALL SELECT * FROM direct.fake) d) AS ref_minus_fake;
-- one loading worker with more merge workers: the pool holds max(N, M)
-- processes and the ones past N only take the index build's range jobs
CREATE TABLE direct.single (LIKE direct.sample);
CREATE TABLE direct.single_ref (LIKE direct.sample);
CREATE INDEX single_id ON direct.single (id);
CREATE INDEX single_ref_id ON direct.single_ref (id);
SELECT count AS pgb_single_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-big.csv', 'OUTPUT=direct.single_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_single_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-big.csv.seek.zst', 'OUTPUT=direct.single', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1', 'MERGE_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.single EXCEPT ALL SELECT * FROM direct.single_ref) d) AS single_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.single_ref EXCEPT ALL SELECT * FROM direct.single) d) AS ref_minus_single;
SELECT count(*) AS single_parent_check
FROM bt_index_parent_check('direct.single_id', heapallindexed => true, rootdescend => true);
-- one process (no pool): an index whose entries fit the sort buffer is built
-- from the buffer (above), one whose buffer spilled (the 8 MB file through
-- the smallest buffer) from its run file
TRUNCATE direct.single, direct.single_ref;
SELECT count AS pgb_single_spilled_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fake.csv', 'OUTPUT=direct.single_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_single_spilled_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fake.csv.seek.zst', 'OUTPUT=direct.single', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1', 'SORT_BUFFER_BYTES=1048576']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.single EXCEPT ALL SELECT * FROM direct.single_ref) d) AS single_spilled_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.single_ref EXCEPT ALL SELECT * FROM direct.single) d) AS ref_minus_single_spilled;
SELECT count(*) AS single_spilled_parent_check
FROM bt_index_parent_check('direct.single_id', heapallindexed => true, rootdescend => true);
-- the cut at PARSE_ERRORS is at the rejected row in input order, whichever
-- slot and worker hit it: with PARSE_ERRORS=1 the second bad row (500) stops
-- the load after the 498 rows before it, as pg_bulkload; 4 workers, 4 KiB slots
TRUNCATE direct.opt_bad, direct.opt_bad_ref;
SELECT count AS pgb_cut_count, parse_errors AS pgb_cut_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=1', 'PARSE_BADFILE=/tmp/direct-bad-pgb.prs']);
SELECT count AS ppbl_cut_count, parse_errors AS ppbl_cut_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=1', 'PARSE_BADFILE=/tmp/direct-bad-ppbl.prs', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS cut_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_cut,
       (SELECT max(id) FROM direct.opt_bad) AS cut_max_id,
       pg_read_file('/tmp/direct-bad-ppbl.prs') = pg_read_file('/tmp/direct-bad-pgb.prs') AS cut_same_badfile;
-- PARSE_BADFILE holds every rejected row's input line, in input order: 4 workers and 1 process
TRUNCATE direct.opt_bad, direct.opt_bad_ref;
SELECT count AS pgb_prs_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-bad-pgb-all.prs', 'LOGFILE=/tmp/direct-bad-pgb.log']);
SELECT count AS ppbl_prs_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-bad-ppbl-all.prs', 'LOGFILE=/tmp/direct-bad-ppbl.log', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT pg_read_file('/tmp/direct-bad-ppbl-all.prs') = pg_read_file('/tmp/direct-bad-pgb-all.prs') AS prs_same_badfile,
       pg_read_file('/tmp/direct-bad-ppbl-all.prs') AS prs_content;
-- LOGFILE through libpgbulkload's logger: pg_bulkload's header, options, the
-- "Parse error" lines in input order and the summary; only the timestamps,
-- the CPU line, the table and our file names differ
CREATE FUNCTION direct.normalize_log(path text) RETURNS text LANGUAGE sql AS $$
  SELECT regexp_replace(regexp_replace(regexp_replace(replace(replace(replace(pg_read_file(path), '.seek.zst', ''), 'opt_bad_ref', 'opt_bad'), 'ppbl', 'pgb'),
                        ' on [^\n]*', ' on <T>', 'g'), 'CPU [^\n]*', 'CPU <T>', 'g'), '/[0-9]{14}_', '/<T>_', 'g')
$$;
CREATE FUNCTION direct.same_log(a text, b text) RETURNS boolean LANGUAGE sql AS $$
  SELECT direct.normalize_log(a) = direct.normalize_log(b)
$$;
SELECT direct.same_log('/tmp/direct-bad-ppbl.log', '/tmp/direct-bad-pgb.log') AS prs_same_log,
       regexp_replace(pg_read_file('/tmp/direct-bad-ppbl.log'), ' on [^\n]*', ' on <T>', 'g') AS ppbl_log;
TRUNCATE direct.opt_bad;
SELECT count AS ppbl_prs1_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-bad-ppbl.prs', 'PARALLEL_WORKERS=1']);
SELECT pg_read_file('/tmp/direct-bad-ppbl.prs') = pg_read_file('/tmp/direct-bad-pgb-all.prs') AS prs1_same_badfile;
-- LIMIT counts the rows that pass, in input order: the first 400 of them with
-- a bad row among them, then the input is not read on (as pg_bulkload counts)
TRUNCATE direct.opt_bad, direct.opt_bad_ref;
SELECT count AS pgb_limit_count, parse_errors AS pgb_limit_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'LIMIT=400']);
SELECT count AS ppbl_limit_count, parse_errors AS ppbl_limit_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'LIMIT=400', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS limit_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_limit,
       (SELECT max(id) FROM direct.opt_bad) AS limit_max_id;
TRUNCATE direct.opt_bad;
SELECT count AS ppbl_limit1_count, parse_errors AS ppbl_limit1_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'LIMIT=400', 'PARALLEL_WORKERS=1']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS limit1_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_limit1;
-- the same cut, LIMIT and badfile on the leader FILTER route (VOLATILE)
TRUNCATE direct.opt_bad, direct.opt_bad_ref;
SELECT count AS pgb_vcut_count, parse_errors AS pgb_vcut_errors
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=1', 'LIMIT=450', 'PARSE_BADFILE=/tmp/direct-bad-pgb.prs', 'FILTER=direct.identity_row(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_vcut_count, parse_errors AS ppbl_vcut_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=1', 'LIMIT=450', 'PARSE_BADFILE=/tmp/direct-bad-ppbl.prs', 'FILTER=direct.identity_row(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS vcut_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_vcut,
       pg_read_file('/tmp/direct-bad-ppbl.prs') = pg_read_file('/tmp/direct-bad-pgb.prs') AS vcut_same_badfile;
-- a LIMIT that lands on a FILTER result the response had no room for (the
-- leader carries it to the next request): the row is loaded, not lost.  The
-- FILTER widens every row so that a 2 KiB exchange holds one result at a time.
CREATE FUNCTION direct.widen_row(bigint, timestamp, text, integer) RETURNS direct.opt_bad
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, repeat($3, 40), $4';
DO $$
DECLARE l int; c bigint;
BEGIN
  FOR l IN 1..60 LOOP
    TRUNCATE direct.opt_bad;
    SELECT count INTO c FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'LIMIT=' || l, 'PARALLEL_WORKERS=2', 'BATCH_BYTES=1024', 'FILTER=direct.widen_row(bigint,timestamp,text,integer)']);
    IF c <> l THEN RAISE EXCEPTION 'LIMIT % loaded % rows', l, c; END IF;
  END LOOP;
END $$;
SELECT count(*) = 60 AS limit_carry_same_count FROM direct.opt_bad;
-- EXTENT_BLOCKS as an option: many small extents give the same rows as pg_bulkload
TRUNCATE direct.opt_bad, direct.opt_bad_ref;
SELECT count AS pgb_extent16_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-bad.csv', 'OUTPUT=direct.opt_bad_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1']);
SELECT count AS ppbl_extent16_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-bad.csv.seek.zst', 'OUTPUT=direct.opt_bad', 'TYPE=CSV', 'WRITER=DIRECT', 'PARSE_ERRORS=-1', 'PARALLEL_WORKERS=4', 'EXTENT_BLOCKS=16']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.opt_bad EXCEPT ALL SELECT * FROM direct.opt_bad_ref) d) AS extent16_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.opt_bad_ref EXCEPT ALL SELECT * FROM direct.opt_bad) d) AS ref_minus_extent16;
-- a FILTER with DEFAULT arguments takes them for the fields a record lacks:
-- two CSV columns feed a four-argument function, in both placements, the
-- same rows as pg_bulkload
COPY (SELECT format('%s,2026-01-01 00:00:00', g) FROM generate_series(1, 1000) g) TO '/tmp/direct-two.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-two.csv
CREATE TABLE direct.dflt (LIKE direct.sample);
CREATE TABLE direct.dflt_ref (LIKE direct.sample);
CREATE FUNCTION direct.with_defaults(bigint, timestamp, text DEFAULT 'dflt', integer DEFAULT 9) RETURNS direct.dflt
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS 'SELECT $1, $2, $3, $4';
CREATE FUNCTION direct.with_defaults_volatile(bigint, timestamp, text DEFAULT 'dflt', integer DEFAULT 9) RETURNS direct.dflt
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, $3, $4';
SELECT count AS pgb_dflt_safe_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-two.csv', 'OUTPUT=direct.dflt_ref', 'TYPE=CSV',
    'FILTER=direct.with_defaults(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_dflt_safe_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-two.csv.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=CSV',
    'FILTER=direct.with_defaults(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM direct.dflt WHERE label = 'dflt' AND bucket = 9) AS dflt_safe_defaulted,
       (SELECT count(*) FROM (SELECT * FROM direct.dflt EXCEPT ALL SELECT * FROM direct.dflt_ref) d) AS dflt_safe_minus_ref;
SELECT count AS ppbl_dflt_volatile_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-two.csv.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=CSV', 'TRUNCATE=YES',
    'FILTER=direct.with_defaults_volatile(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=4096']);
SELECT (SELECT count(*) FROM direct.dflt WHERE label = 'dflt' AND bucket = 9) AS dflt_volatile_defaulted,
       (SELECT count(*) FROM (SELECT * FROM direct.dflt EXCEPT ALL SELECT * FROM direct.dflt_ref) d) AS dflt_volatile_minus_ref;
-- a FILTER without arguments takes one row per empty line, as in pg_bulkload
CREATE SEQUENCE direct.noarg_seq;
CREATE FUNCTION direct.noarg() RETURNS direct.dflt LANGUAGE sql VOLATILE
AS $$SELECT nextval('direct.noarg_seq'), timestamp '2026-01-01 00:00:00', 'noarg', 0$$;
DO $$ DECLARE o oid; BEGIN
  o := lo_from_bytea(0, convert_to(E'\n\n\n\n\n', 'UTF8'));
  PERFORM lo_export(o, '/tmp/direct-empty-lines.csv');
  PERFORM lo_unlink(o);
END $$;
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-empty-lines.csv
TRUNCATE direct.dflt, direct.dflt_ref;
SELECT count AS pgb_noarg_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-empty-lines.csv', 'OUTPUT=direct.dflt_ref', 'TYPE=CSV', 'FILTER=direct.noarg()']);
SELECT count AS ppbl_noarg_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-empty-lines.csv.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=CSV', 'FILTER=direct.noarg()', 'PARALLEL_WORKERS=2']);
SELECT count(*) AS noarg_rows FROM direct.dflt;
-- the first page a load adds is in WAL as a full-page image written by the
-- leader (pg_bulkload does the same, so recovery knows the XID), whether a
-- worker or the leader itself wrote the extent; no loadstatus file stays behind
CREATE EXTENSION IF NOT EXISTS pg_walinspect;
TRUNCATE direct.dflt;
SELECT pg_current_wal_insert_lsn() AS lsn_before \gset
SELECT count AS wal_probe_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-good.csv.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT count(*) AS first_page_fpi FROM pg_get_wal_records_info(:'lsn_before', pg_current_wal_insert_lsn())
 WHERE resource_manager = 'XLOG' AND record_type = 'FPI'
   AND block_ref LIKE '%/' || pg_relation_filenode('direct.dflt') || ' fork main blk 0%';
TRUNCATE direct.dflt;
SELECT pg_current_wal_insert_lsn() AS lsn_before \gset
SELECT count AS wal_probe_single_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-good.csv.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=CSV', 'PARALLEL_WORKERS=1']);
SELECT count(*) AS first_page_fpi_single FROM pg_get_wal_records_info(:'lsn_before', pg_current_wal_insert_lsn())
 WHERE resource_manager = 'XLOG' AND record_type = 'FPI'
   AND block_ref LIKE '%/' || pg_relation_filenode('direct.dflt') || ' fork main blk 0%';
SELECT count(*) AS leftover_loadstatus FROM pg_ls_dir('pg_bulkload') AS f WHERE f LIKE '%.loadstatus';
-- the files pg_bulkload writes must not be the input, as in pg_bulkload
\set ON_ERROR_STOP off
SELECT count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-two.csv.seek.zst', 'OUTPUT=direct.dflt', 'LOGFILE=/tmp/direct-two.csv',
                                  'PARALLEL_WORKERS=2']);
\set ON_ERROR_STOP on
-- TYPE = BINARY: fixed-length records converted by libpgbulkload's parser in
-- the workers, through 1 KiB slots, the same rows as pg_bulkload; with SKIP,
-- with a worker-side (SAFE) and a leader-side (VOLATILE) FILTER, and a file
-- whose last record is cut short (both warn of the tail and leave it out)
COPY (SELECT lpad(g::text, 8) || to_char(timestamp '2026-01-01 00:00:00', 'YYYY-MM-DD HH24:MI:SS')
             || rpad('r' || g, 6) || lpad((g % 7)::text, 2)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-fixed.dat';
\! seekzstdsep convert --frame-size 1048576 --finder fixed --finder-arg 36 /tmp/direct-fixed.dat
CREATE TABLE direct.fixed_ref (LIKE direct.sample);
CREATE TABLE direct.fixed (LIKE direct.sample);
SELECT skip AS pgb_fixed_skip, count AS pgb_fixed_count
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fixed.dat', 'OUTPUT=direct.fixed_ref', 'TYPE=BINARY', 'WRITER=DIRECT',
                                  'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2']);
SELECT skip AS ppbl_fixed_skip, count AS ppbl_fixed_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY', 'WRITER=DIRECT',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2',
                     'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
-- WORKER_AFFINITY=YES pins the workers and the leader each to a CPU: the same
-- rows, twice in one session (the leader's CPU set is put back, so the second load pins the same way;
-- parallel/run.sh counts the "pinned to CPU" log lines per CPU)
TRUNCATE direct.fixed;
SELECT count AS ppbl_affinity_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY', 'WRITER=DIRECT',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2',
                     'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024', 'WORKER_AFFINITY=YES']);
TRUNCATE direct.fixed;
SELECT count AS ppbl_affinity_again_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY', 'WRITER=DIRECT',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2',
                     'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024', 'WORKER_AFFINITY=YES']);
-- a load that fails after the workers are done (a duplicate on a unique index, found when the
-- leader builds the index) gives the leader its CPU set back too: the load after it pins the
-- same way (expected error)
CREATE TABLE direct.fixed_unique (LIKE direct.sample);
CREATE UNIQUE INDEX fixed_unique_bucket ON direct.fixed_unique (bucket);
\set ON_ERROR_STOP off
SELECT count AS affinity_duplicate_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed_unique', 'TYPE=BINARY', 'WRITER=DIRECT',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2',
                     'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024', 'WORKER_AFFINITY=YES']);
\set ON_ERROR_STOP on
TRUNCATE direct.fixed;
SELECT count AS ppbl_affinity_after_error_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY', 'WRITER=DIRECT',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'SKIP=2',
                     'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024', 'WORKER_AFFINITY=YES']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.fixed EXCEPT ALL SELECT * FROM direct.fixed_ref) d) AS fixed_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.fixed_ref EXCEPT ALL SELECT * FROM direct.fixed) d) AS ref_minus_fixed;
CREATE FUNCTION direct.upper_sample(bigint, timestamp, text, integer) RETURNS direct.fixed
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS 'SELECT $1, $2, upper($3), $4';
CREATE FUNCTION direct.upper_sample_volatile(bigint, timestamp, text, integer) RETURNS direct.fixed
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, upper($3), $4';
TRUNCATE direct.fixed;
SELECT count AS fixed_safe_filter_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                     'FILTER=direct.upper_sample(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT count(*) AS fixed_safe_filter_upper FROM direct.fixed WHERE label = upper(label) AND label LIKE 'R%';
TRUNCATE direct.fixed;
SELECT count AS fixed_volatile_filter_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                     'FILTER=direct.upper_sample_volatile(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT count(*) AS fixed_volatile_filter_upper FROM direct.fixed WHERE label = upper(label) AND label LIKE 'R%';
-- a leader FILTER returning an anonymous record (OUT parameters): its row type is
-- registered in the leader's typcache only, so the coercion check must run there
CREATE FUNCTION direct.upper_record(bigint, timestamp, text, integer, OUT bigint, OUT timestamp, OUT text, OUT integer) RETURNS record
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, upper($3), $4';
CREATE FUNCTION direct.upper_record_coerced(bigint, timestamp, text, integer, OUT bigint, OUT timestamp, OUT text, OUT smallint) RETURNS record
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, upper($3), $4::smallint';
TRUNCATE direct.fixed, direct.fixed_ref;
SELECT count AS pgb_record_filter_count
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fixed.dat', 'OUTPUT=direct.fixed_ref', 'TYPE=BINARY', 'WRITER=DIRECT',
                                  'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                                  'FILTER=direct.upper_record(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_record_filter_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                     'FILTER=direct.upper_record(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.fixed EXCEPT ALL SELECT * FROM direct.fixed_ref) d) AS record_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.fixed_ref EXCEPT ALL SELECT * FROM direct.fixed) d) AS ref_minus_record;
TRUNCATE direct.fixed;
SELECT count AS ppbl_record_coerced_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                     'FILTER=direct.upper_record_coerced(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.fixed EXCEPT ALL SELECT * FROM direct.fixed_ref) d) AS coerced_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.fixed_ref EXCEPT ALL SELECT * FROM direct.fixed) d) AS ref_minus_coerced;
-- BINARY with fewer COLs than the leader FILTER has arguments: the workers'
-- parser makes the argument tuples, the FILTER's DEFAULTs fill the rest
TRUNCATE direct.dflt, direct.dflt_ref;
SELECT count AS pgb_fixed_dflt_count
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fixed.dat', 'OUTPUT=direct.dflt_ref', 'TYPE=BINARY', 'WRITER=DIRECT',
                                  'COL=CHAR(8)', 'COL=CHAR(19)', 'STRIDE=36',
                                  'FILTER=direct.with_defaults_volatile(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_fixed_dflt_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed.dat.seek.zst', 'OUTPUT=direct.dflt', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'STRIDE=36',
                     'FILTER=direct.with_defaults_volatile(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.dflt EXCEPT ALL SELECT * FROM direct.dflt_ref) d) AS fixed_dflt_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dflt_ref EXCEPT ALL SELECT * FROM direct.dflt) d) AS ref_minus_fixed_dflt;
DO $$ DECLARE o oid; BEGIN
  o := lo_from_bytea(0, pg_read_binary_file('/tmp/direct-fixed.dat') || '0123456789'::bytea);
  PERFORM lo_export(o, '/tmp/direct-fixed-tail.dat');
  PERFORM lo_unlink(o);
END $$;
\! seekzstdsep convert --frame-size 1048576 --finder fixed --finder-arg 36 /tmp/direct-fixed-tail.dat
TRUNCATE direct.fixed, direct.fixed_ref;
SELECT count AS pgb_tail_count
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fixed-tail.dat', 'OUTPUT=direct.fixed_ref', 'TYPE=BINARY',
                                  'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36']);
SELECT count AS ppbl_tail_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed-tail.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'PARALLEL_WORKERS=2']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.fixed EXCEPT ALL SELECT * FROM direct.fixed_ref) d) AS tail_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.fixed_ref EXCEPT ALL SELECT * FROM direct.fixed) d) AS ref_minus_tail;
-- BINARY stops at PARSE_ERRORS like CSV: a bad id at record 500, 1 KiB slots,
-- one process -> the 499 records before it, nothing from later slots
COPY (SELECT lpad(CASE WHEN g = 500 THEN 'x' ELSE g::text END, 8) || to_char(timestamp '2026-01-01 00:00:00', 'YYYY-MM-DD HH24:MI:SS')
             || rpad('r' || g, 6) || lpad((g % 7)::text, 2)
      FROM generate_series(1, 1000) g) TO '/tmp/direct-fixed-bad.dat';
\! seekzstdsep convert --frame-size 1048576 --finder fixed --finder-arg 36 /tmp/direct-fixed-bad.dat
TRUNCATE direct.fixed;
SELECT count AS fixed_stop_count, parse_errors AS fixed_stop_errors
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed-bad.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36', 'PARALLEL_WORKERS=1', 'BATCH_BYTES=1024']);
SELECT count(*) AS fixed_stop_rows, max(id) AS fixed_stop_max_id FROM direct.fixed;
-- its PARSE_BADFILE holds the rejected record's 36 bytes, as pg_bulkload's
TRUNCATE direct.fixed, direct.fixed_ref;
SELECT count AS pgb_fixed_bad_count
FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-fixed-bad.dat', 'OUTPUT=direct.fixed_ref', 'TYPE=BINARY', 'WRITER=DIRECT',
                                  'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                                  'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-fixed-pgb.prs']);
SELECT count AS ppbl_fixed_bad_count
FROM ppbl.load(ARRAY['INPUT=/tmp/direct-fixed-bad.dat.seek.zst', 'OUTPUT=direct.fixed', 'TYPE=BINARY',
                     'COL=CHAR(8)', 'COL=CHAR(19)', 'COL=CHAR(6)', 'COL=CHAR(2)', 'STRIDE=36',
                     'PARSE_ERRORS=-1', 'PARSE_BADFILE=/tmp/direct-fixed-ppbl.prs', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT pg_read_binary_file('/tmp/direct-fixed-ppbl.prs') = pg_read_binary_file('/tmp/direct-fixed-pgb.prs') AS fixed_same_badfile,
       length(pg_read_binary_file('/tmp/direct-fixed-ppbl.prs')) AS fixed_badfile_bytes;
-- TYPE = FUNCTION keeps pg_bulkload's own path
CREATE FUNCTION direct.gen10() RETURNS SETOF direct.sample LANGUAGE sql AS 'SELECT id, observed_at, label, bucket FROM direct.reference ORDER BY id LIMIT 10';
SELECT count AS function_count FROM ppbl.load(ARRAY['INPUT=direct.gen10()', 'OUTPUT=direct.opt', 'TYPE=FUNCTION', 'TRUNCATE=YES']);
-- WRITER = BUFFERED: the workers parse, convert, filter and check; the leader
-- inserts every row in input order through pg_bulkload's BufferedWriter
-- (heap_insert with WAL, its index spooler).  The same rows and index as
-- pg_bulkload with 4 workers and 1 process, with a PARALLEL SAFE FILTER and
-- with a VOLATILE one that reads the table as it fills (the rows before are
-- visible to it, as they are in pg_bulkload)
COPY (SELECT format('%s,2026-01-01 00:00:00,row%s,%s', g, g, g % 7) FROM generate_series(1, 300) g) TO '/tmp/direct-buf.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-buf.csv
CREATE TABLE direct.buf (id bigint PRIMARY KEY, observed_at timestamp, label text, bucket integer);
CREATE TABLE direct.buf_ref (LIKE direct.buf INCLUDING INDEXES);
SELECT count AS pgb_buf_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-buf.csv', 'OUTPUT=direct.buf_ref', 'TYPE=CSV', 'WRITER=BUFFERED']);
SELECT count AS ppbl_buf_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf,
       (SELECT count(*) FROM bt_index_parent_check('direct.buf_pkey', heapallindexed => true, rootdescend => true)) AS buf_index_check;
TRUNCATE direct.buf;
SELECT count AS ppbl_buf1_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=1']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf1_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf1;
CREATE FUNCTION direct.upper_buf(bigint, timestamp, text, integer) RETURNS direct.buf
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS 'SELECT $1, $2, upper($3), $4';
CREATE FUNCTION direct.rows_so_far(bigint, timestamp, text, integer) RETURNS direct.buf
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, (SELECT count(*) FROM direct.buf)::text, $4';
CREATE FUNCTION direct.rows_so_far_ref(bigint, timestamp, text, integer) RETURNS direct.buf_ref
LANGUAGE sql VOLATILE AS 'SELECT $1, $2, (SELECT count(*) FROM direct.buf_ref)::text, $4';
TRUNCATE direct.buf, direct.buf_ref;
SELECT count AS pgb_buf_safe_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-buf.csv', 'OUTPUT=direct.buf_ref', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.upper_buf(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_buf_safe_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.upper_buf(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf_safe_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf_safe,
       (SELECT count(*) FROM direct.buf WHERE label LIKE 'ROW%') AS buf_safe_upper;
TRUNCATE direct.buf, direct.buf_ref;
SELECT count AS pgb_buf_volatile_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-buf.csv', 'OUTPUT=direct.buf_ref', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.rows_so_far_ref(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_buf_volatile_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.rows_so_far(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf_volatile_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf_volatile,
       (SELECT string_agg(label, ',' ORDER BY id) FROM direct.buf WHERE id <= 5) AS buf_volatile_first_labels;
-- a VOLATILE FILTER marked PARALLEL SAFE still runs in the leader under
-- BUFFERED: only there it sees the rows inserted before it
CREATE FUNCTION direct.rows_so_far_safe(bigint, timestamp, text, integer) RETURNS direct.buf
LANGUAGE sql VOLATILE PARALLEL SAFE AS 'SELECT $1, $2, (SELECT count(*) FROM direct.buf)::text, $4';
TRUNCATE direct.buf;
SELECT count AS ppbl_buf_volatile_safe_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.rows_so_far_safe(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf_volatile_safe_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf_volatile_safe;
-- a PARALLEL RESTRICTED FILTER runs in the leader; the rows are the same as pg_bulkload's
CREATE FUNCTION direct.upper_buf_restricted(bigint, timestamp, text, integer) RETURNS direct.buf
LANGUAGE sql IMMUTABLE PARALLEL RESTRICTED AS 'SELECT $1, $2, upper($3), $4';
TRUNCATE direct.buf, direct.buf_ref;
SELECT count AS pgb_buf_restricted_count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-buf.csv', 'OUTPUT=direct.buf_ref', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.upper_buf(bigint,timestamp,text,integer)']);
SELECT count AS ppbl_buf_restricted_count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'FILTER=direct.upper_buf_restricted(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.buf EXCEPT ALL SELECT * FROM direct.buf_ref) d) AS buf_restricted_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.buf_ref EXCEPT ALL SELECT * FROM direct.buf) d) AS ref_minus_buf_restricted;
-- a BUFFERED load rolls back with its transaction
BEGIN;
TRUNCATE direct.buf;
SELECT count AS buf_in_tx FROM ppbl.load(ARRAY['INPUT=/tmp/direct-buf.csv.seek.zst', 'OUTPUT=direct.buf', 'TYPE=CSV', 'WRITER=BUFFERED', 'PARALLEL_WORKERS=4', 'BATCH_BYTES=1024']);
SELECT count(*) AS buf_visible_inside FROM direct.buf;
ROLLBACK;
SELECT count(*) AS buf_after_rollback FROM direct.buf;
-- an invalid keyword is an error
\set ON_ERROR_STOP off
SELECT count FROM ppbl.load(ARRAY['INPUT=' || :'path', 'OUTPUT=direct.opt', 'NO_SUCH_OPTION=1']);
\set ON_ERROR_STOP on

-- nothing of ours stays in shared memory: no long-record segment, and the
-- dynamic shared memory segments are as many as before this script
SELECT count(*) AS leftover_segments FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'ppbl-%';
SELECT (SELECT count(*) FROM pg_ls_dir('/dev/shm') AS f WHERE f LIKE 'PostgreSQL.%') - (SELECT n FROM shm_at_start) AS dsm_delta;
-- appending to a table that already holds rows: the indexes must keep the
-- entries of the old rows (merged with the old index file, as pg_bulkload)
CREATE TABLE direct.appended (LIKE direct.sample);
CREATE UNIQUE INDEX appended_id ON direct.appended (id);
CREATE INDEX appended_time ON direct.appended (observed_at);
INSERT INTO direct.appended SELECT id + 10000000, observed_at, label, bucket FROM direct.reference LIMIT 1000;
BEGIN;
SET LOCAL statement_timeout = '300s';
SELECT * FROM direct.load('direct.appended', :'path', NULL, 4, 64, 16, 1048576);
COMMIT;
SELECT count(*) AS appended_rows FROM direct.appended;
SELECT c.relname,
       (SELECT count(*) FROM bt_index_parent_check(c.oid, heapallindexed => true, rootdescend => true)) AS parent_check
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
WHERE i.indrelid = 'direct.appended'::regclass ORDER BY c.relname;
SET enable_seqscan = off;
SELECT (SELECT count(*) FROM direct.indexed WHERE id BETWEEN 1000 AND 1999) AS id_range,
       (SELECT count(*) FROM direct.indexed WHERE bucket % 2 = 0 AND bucket = 4) AS partial_hits,
       (SELECT count(*) FROM direct.indexed WHERE upper(label) = (SELECT upper(label) FROM direct.reference WHERE id = 42)) AS expression_hits,
       (SELECT count(*) FROM direct.indexed WHERE label = (SELECT label FROM direct.reference WHERE id = 42)) AS hash_hits,
       (SELECT count(*) FROM direct.reference WHERE id BETWEEN 1000 AND 1999) AS reference_id_range,
       (SELECT count(*) FROM direct.reference WHERE bucket % 2 = 0 AND bucket = 4) AS reference_partial_hits;
SELECT (SELECT count(*) FROM direct.appended WHERE id > 10000000) AS appended_old_rows_by_index,
       (SELECT count(*) FROM direct.appended WHERE id BETWEEN 1000 AND 1999) AS appended_id_range;
RESET enable_seqscan;
-- duplicates on a unique index (DUPLICATE_ERRORS, ON_DUPLICATE_KEEP,
-- DUPLICATE_BADFILE): the merge with the old index deletes the loser's heap
-- row as pg_bulkload does.  The same input into the same table gives
-- pg_bulkload's rows, counts and bad file, with KEEP = NEW and KEEP = OLD; the
-- two copies of a new row are identical, so the survivor does not depend on
-- the order the workers placed them.  Without DUPLICATE_ERRORS a duplicate
-- is the sort's ERROR, as in pg_bulkload; past the limit it is the merge's.
CREATE TABLE direct.dup (id bigint, observed_at timestamp, label text, bucket integer);
CREATE UNIQUE INDEX dup_id ON direct.dup (id);
CREATE TABLE direct.dup_ref (LIKE direct.dup INCLUDING INDEXES);
COPY (SELECT format('%s,2026-01-02 00:00:00,new%s,%s', g, g, g % 7)
      FROM (SELECT g FROM generate_series(990, 1010) g UNION ALL SELECT 1005 UNION ALL SELECT 1007) s) TO '/tmp/direct-dup.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-dup.csv
CREATE FUNCTION direct.reset_dup() RETURNS void LANGUAGE sql AS $$
  TRUNCATE direct.dup, direct.dup_ref;
  INSERT INTO direct.dup SELECT g, '2026-01-01', 'old', g % 7 FROM generate_series(1, 1000) g;
  INSERT INTO direct.dup_ref SELECT * FROM direct.dup;
$$;
CREATE FUNCTION direct.same_dup_file(a text, b text) RETURNS boolean LANGUAGE sql AS $$
  SELECT (SELECT string_agg(l, E'\n' ORDER BY l) FROM regexp_split_to_table(pg_read_file(a), E'\n') l) =
         (SELECT string_agg(l, E'\n' ORDER BY l) FROM regexp_split_to_table(pg_read_file(b), E'\n') l)
$$;
SELECT direct.reset_dup();
SELECT count, duplicate_new AS pgb_dup_new_keepnew, duplicate_old AS pgb_dup_old_keepnew
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=NEW', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count, duplicate_new AS ppbl_dup_new_keepnew, duplicate_old AS ppbl_dup_old_keepnew
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=NEW', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM direct.dup) AS keepnew_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS keepnew_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_keepnew,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS keepnew_same_badfile,
       (SELECT count(*) FROM bt_index_parent_check('direct.dup_id', heapallindexed => true, rootdescend => true)) AS keepnew_index_check;
SELECT direct.reset_dup();
SELECT count, duplicate_new AS pgb_dup_new_keepold, duplicate_old AS pgb_dup_old_keepold
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count, duplicate_new AS ppbl_dup_new_keepold, duplicate_old AS ppbl_dup_old_keepold
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=1']);
SELECT (SELECT count(*) FROM direct.dup) AS keepold_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS keepold_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_keepold,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS keepold_same_badfile,
       (SELECT count(*) FROM bt_index_parent_check('direct.dup_id', heapallindexed => true, rootdescend => true)) AS keepold_index_check;
-- the same with merge-only processes (one reader, four merge workers): the
-- groups of duplicates come from the merge workers' files to the leader
SELECT direct.reset_dup();
SELECT count, duplicate_new AS pgb_dup_new_merged, duplicate_old AS pgb_dup_old_merged
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count, duplicate_new AS ppbl_dup_new_merged, duplicate_old AS ppbl_dup_old_merged
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=1', 'MERGE_WORKERS=4']);
SELECT (SELECT count(*) FROM direct.dup) AS merged_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS merged_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_merged,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS merged_same_badfile,
       (SELECT count(*) FROM bt_index_parent_check('direct.dup_id', heapallindexed => true, rootdescend => true)) AS merged_index_check;
-- the old rows were updated before the load: the index still has the entries
-- of their dead versions, which are not the old row (pg_bulkload skips them);
-- KEEP=OLD deletes the new rows only, KEEP=NEW the live old rows only
SELECT direct.reset_dup();
UPDATE direct.dup SET label = 'old2';
UPDATE direct.dup_ref SET label = 'old2';
SELECT count, duplicate_new AS pgb_upd_dup_new, duplicate_old AS pgb_upd_dup_old
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count, duplicate_new AS ppbl_upd_dup_new, duplicate_old AS ppbl_upd_dup_old
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=OLD', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM direct.dup) AS upd_keepold_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS upd_keepold_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_upd_keepold,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS upd_keepold_same_badfile,
       (SELECT count(*) FROM bt_index_parent_check('direct.dup_id', heapallindexed => true, rootdescend => true)) AS upd_keepold_index_check;
-- every kept old row is reachable through the index: its entry must keep the
-- root TID of the HOT chain, not the live member the visibility check found
SET enable_seqscan = off;
SELECT count(*) AS upd_keepold_rows_by_index FROM direct.dup WHERE id >= 0;
RESET enable_seqscan;
SELECT direct.reset_dup();
UPDATE direct.dup SET label = 'old2';
UPDATE direct.dup_ref SET label = 'old2';
SELECT count, duplicate_new AS pgb_upd_dup_new_keepnew, duplicate_old AS pgb_upd_dup_old_keepnew
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=NEW', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count, duplicate_new AS ppbl_upd_dup_new_keepnew, duplicate_old AS ppbl_upd_dup_old_keepnew
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'ON_DUPLICATE_KEEP=NEW', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM direct.dup) AS upd_keepnew_rows,
       (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS upd_keepnew_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_upd_keepnew,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS upd_keepnew_same_badfile;
-- an empty table with DUPLICATE_ERRORS: the merge runs against no old index
TRUNCATE direct.dup, direct.dup_ref;
SELECT count AS pgb_empty_count, duplicate_new AS pgb_empty_dup_new
  FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count AS ppbl_empty_count, duplicate_new AS ppbl_empty_dup_new
  FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=50', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=4']);
SELECT (SELECT count(*) FROM (SELECT * FROM direct.dup EXCEPT ALL SELECT * FROM direct.dup_ref) d) AS empty_minus_ref,
       (SELECT count(*) FROM (SELECT * FROM direct.dup_ref EXCEPT ALL SELECT * FROM direct.dup) d) AS ref_minus_empty,
       direct.same_dup_file('/tmp/direct-dup-ppbl.dup', '/tmp/direct-dup-pgb.dup') AS empty_same_badfile;
SELECT direct.reset_dup();
\set ON_ERROR_STOP off
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=5', 'DUPLICATE_BADFILE=/tmp/direct-dup-pgb.dup']);
SELECT count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=5', 'DUPLICATE_BADFILE=/tmp/direct-dup-ppbl.dup', 'PARALLEL_WORKERS=4']);
SELECT count FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count FROM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
\set ON_ERROR_STOP on
SELECT (SELECT count(*) FROM direct.dup) AS dup_rows_after_errors, (SELECT count(*) FROM direct.dup_ref) AS ref_rows_after_errors;

SELECT count(*) AS remaining_workers
FROM pg_stat_activity WHERE backend_type = 'pg_parallel_bulkload worker';
-- a worker's ERROR reaches the client with its DETAIL, as pg_bulkload's does
SELECT direct.reset_dup();
DO $$
DECLARE
  pgb_msg text; pgb_detail text; ppbl_msg text; ppbl_detail text;
BEGIN
  BEGIN
    PERFORM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-dup.csv', 'OUTPUT=direct.dup_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
  EXCEPTION WHEN unique_violation THEN
    GET STACKED DIAGNOSTICS pgb_msg = MESSAGE_TEXT, pgb_detail = PG_EXCEPTION_DETAIL;
  END;
  BEGIN
    PERFORM ppbl.load(ARRAY['INPUT=/tmp/direct-dup.csv.seek.zst', 'OUTPUT=direct.dup', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
  EXCEPTION WHEN unique_violation THEN
    GET STACKED DIAGNOSTICS ppbl_msg = MESSAGE_TEXT, ppbl_detail = PG_EXCEPTION_DETAIL;
  END;
  IF pgb_msg IS NULL OR ppbl_msg IS NULL THEN
    RAISE EXCEPTION 'expected a unique_violation from both loaders (pg_bulkload: %, ppbl: %)', pgb_msg, ppbl_msg;
  END IF;
  -- which of the duplicated keys a sort meets first depends on the sort
  -- (tuplesort's qsort in pg_bulkload, the sort buffers and the merge in
  -- ppbl): the message and the form of the detail are the same, the key
  -- named in it need not be
  IF ppbl_msg NOT LIKE 'could not create unique index%' OR pgb_msg NOT LIKE 'could not create unique index%'
     OR ppbl_detail !~ '^Key \(id\)=\(\d+\) is duplicated\.$' OR pgb_detail !~ '^Key \(id\)=\(\d+\) is duplicated\.$' THEN
    RAISE EXCEPTION 'worker error differs: % / % vs pg_bulkload % / %', ppbl_msg, ppbl_detail, pgb_msg, pgb_detail;
  END IF;
  RAISE NOTICE 'worker error detail matches pg_bulkload: %', ppbl_detail;
END $$;

\ir duplicate_order.sql
\ir run_indexes.sql
\ir input_range.sql
\ir registered_workers.sql
\ir index_stats.sql
\ir long_values.sql
