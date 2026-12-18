-- Indexed columns holding long values.  A value the toaster moves to the
-- TOAST table is indexed as that table holds it, raw or compressed, as
-- pg_bulkload's spooler reads it back from there: the same leaf keys as
-- pg_bulkload's, for an index of the column, of an expression, of the whole
-- row and under a predicate, in a pool and in one process.  An entry over
-- the btree limit (BTMaxItemSize, 2,704 bytes) ends the load with
-- PostgreSQL's ERROR 54000, as it ends pg_bulkload's; one of the limit
-- loads.  Included by
-- direct.sql (schema direct, ppbl.load).
CREATE EXTENSION IF NOT EXISTS pageinspect;
-- the key bytes of an index's leaf items, the high keys left out
CREATE FUNCTION direct.leaf_keys(idx regclass) RETURNS SETOF text LANGUAGE sql AS $$
  SELECT i.data
  FROM generate_series(1, pg_relation_size(idx) / 8192 - 1) b,
       LATERAL bt_page_stats(idx::text, b) s,
       LATERAL bt_page_items(idx::text, b) i
  WHERE s.type = 'l' AND (s.btpo_next = 0 OR i.itemoffset > 1)
$$;
-- t against ref: the rows and the leaf keys of each index (paired in creation
-- order) one has and the other has not, both ways; t's indexes amcheck
-- passes; t's values the TOAST table holds
CREATE FUNCTION direct.long_values_differ(t regclass, ref regclass, OUT rows_differ bigint, OUT keys_differ bigint,
                                          OUT indexes_checked bigint, OUT external_values bigint)
LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('SELECT (SELECT count(*) FROM (TABLE %1$s EXCEPT ALL TABLE %2$s) d)
                       + (SELECT count(*) FROM (TABLE %2$s EXCEPT ALL TABLE %1$s) d)', t, ref) INTO rows_differ;
  WITH a AS (SELECT indexrelid::regclass AS i, row_number() OVER (ORDER BY indexrelid) AS n FROM pg_index WHERE indrelid = t),
       b AS (SELECT indexrelid::regclass AS i, row_number() OVER (ORDER BY indexrelid) AS n FROM pg_index WHERE indrelid = ref)
  SELECT coalesce(sum((SELECT count(*) FROM (SELECT direct.leaf_keys(a.i) EXCEPT ALL SELECT direct.leaf_keys(b.i)) d)
                    + (SELECT count(*) FROM (SELECT direct.leaf_keys(b.i) EXCEPT ALL SELECT direct.leaf_keys(a.i)) d)), 0)
  INTO keys_differ FROM a JOIN b USING (n);
  SELECT count(*) INTO indexes_checked
  FROM pg_index i, LATERAL (SELECT bt_index_parent_check(i.indexrelid, heapallindexed => true, rootdescend => true)) c
  WHERE i.indrelid = t;
  EXECUTE format('SELECT count(*) FROM %s WHERE pg_column_toast_chunk_id(v) IS NOT NULL', t) INTO external_values;
END $$;
-- a whole-row index goes through a function: md5(row::text) is not IMMUTABLE
CREATE FUNCTION direct.row_md5(anyelement) RETURNS text IMMUTABLE LANGUAGE plpgsql AS $$
BEGIN
  RETURN md5($1::text);
END $$;
-- the indexes of the column, of an expression, of the whole row and under a predicate
CREATE FUNCTION direct.index_long_values(t text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('CREATE INDEX ON direct.%1$I (v)', t);
  EXECUTE format('CREATE INDEX ON direct.%1$I (md5(v))', t);
  EXECUTE format('CREATE INDEX ON direct.%1$I (direct.row_md5(%1$I))', t);
  EXECUTE format('CREATE INDEX ON direct.%1$I (v) WHERE id %% 2 = 0', t);
END $$;

-- 2,400 bytes of STORAGE EXTERNAL: the TOAST table holds them raw
COPY (SELECT format('%s,%s', i, repeat(md5(i::text), 75)) FROM generate_series(1, 200) i) TO '/tmp/direct-toast-raw.csv';
\! seekzstdsep convert --frame-size 65536 /tmp/direct-toast-raw.csv
CREATE TABLE direct.toast_raw (id int, v text STORAGE EXTERNAL COLLATE "C");
CREATE TABLE direct.toast_raw_ref (LIKE direct.toast_raw INCLUDING STORAGE);
SELECT direct.index_long_values('toast_raw'), direct.index_long_values('toast_raw_ref') \gset
SELECT count AS pgb_toast_raw_rows FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-toast-raw.csv', 'OUTPUT=direct.toast_raw_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_toast_raw_rows FROM ppbl.load(ARRAY['INPUT=/tmp/direct-toast-raw.csv.seek.zst', 'OUTPUT=direct.toast_raw', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
SELECT rows_differ AS toast_raw_minus_ref_workers, keys_differ AS toast_raw_keys_minus_ref_workers,
       indexes_checked = 4 AS same_toast_raw_indexes_checked_workers, external_values = 200 AS same_toast_raw_external_workers
FROM direct.long_values_differ('direct.toast_raw', 'direct.toast_raw_ref');
TRUNCATE direct.toast_raw;
SELECT count AS toast_raw_rows_single FROM ppbl.load(ARRAY['INPUT=/tmp/direct-toast-raw.csv.seek.zst', 'OUTPUT=direct.toast_raw', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1']);
SELECT rows_differ AS toast_raw_minus_ref_single, keys_differ AS toast_raw_keys_minus_ref_single,
       indexes_checked = 4 AS same_toast_raw_indexes_checked_single, external_values = 200 AS same_toast_raw_external_single
FROM direct.long_values_differ('direct.toast_raw', 'direct.toast_raw_ref');

-- 196,608 bytes that pglz makes 2,293: the TOAST table holds them compressed
COPY (SELECT format('%s,%s', i, repeat(md5(i::text), 6144)) FROM generate_series(1, 20) i) TO '/tmp/direct-toast-pglz.csv';
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-toast-pglz.csv
CREATE TABLE direct.toast_pglz (id int, v text COMPRESSION pglz COLLATE "C");
CREATE TABLE direct.toast_pglz_ref (LIKE direct.toast_pglz INCLUDING COMPRESSION);
SELECT direct.index_long_values('toast_pglz'), direct.index_long_values('toast_pglz_ref') \gset
SELECT count AS pgb_toast_pglz_rows FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-toast-pglz.csv', 'OUTPUT=direct.toast_pglz_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_toast_pglz_rows FROM ppbl.load(ARRAY['INPUT=/tmp/direct-toast-pglz.csv.seek.zst', 'OUTPUT=direct.toast_pglz', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
SELECT rows_differ AS toast_pglz_minus_ref_workers, keys_differ AS toast_pglz_keys_minus_ref_workers,
       indexes_checked = 4 AS same_toast_pglz_indexes_checked_workers, external_values = 20 AS same_toast_pglz_external_workers,
       (SELECT count(*) FROM direct.toast_pglz WHERE pg_column_compression(v) = 'pglz') = 20 AS same_toast_pglz_compressed_workers
FROM direct.long_values_differ('direct.toast_pglz', 'direct.toast_pglz_ref');
TRUNCATE direct.toast_pglz;
SELECT count AS toast_pglz_rows_single FROM ppbl.load(ARRAY['INPUT=/tmp/direct-toast-pglz.csv.seek.zst', 'OUTPUT=direct.toast_pglz', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1']);
SELECT rows_differ AS toast_pglz_minus_ref_single, keys_differ AS toast_pglz_keys_minus_ref_single,
       indexes_checked = 4 AS same_toast_pglz_indexes_checked_single, external_values = 20 AS same_toast_pglz_external_single
FROM direct.long_values_differ('direct.toast_pglz', 'direct.toast_pglz_ref');

-- entries over BTMaxItemSize (2,704 bytes, the room of a pivot's slot as
-- well): 3,216 bytes and 2,712 (BTMaxItemSizeNoHeapTid, the most an internal
-- page takes), of STORAGE PLAIN: in the row, raw
CREATE TABLE direct.too_long (id int, v text STORAGE PLAIN COLLATE "C");
CREATE INDEX too_long_v ON direct.too_long (v);
CREATE TABLE direct.too_long_ref (LIKE direct.too_long INCLUDING STORAGE INCLUDING INDEXES);
-- a load's ERROR as its SQLSTATE, message and detail, the index's name and
-- the row's TID left out; '' for none
CREATE FUNCTION direct.load_error(options text[], ppbl bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  state text; msg text; detail text;
BEGIN
  IF ppbl THEN
    PERFORM ppbl.load(options);
  ELSE
    PERFORM pgbulkload.pg_bulkload(options);
  END IF;
  RETURN '';
EXCEPTION WHEN OTHERS THEN
  GET STACKED DIAGNOSTICS state = RETURNED_SQLSTATE, msg = MESSAGE_TEXT, detail = PG_EXCEPTION_DETAIL;
  RETURN state || ' ' || regexp_replace(msg, ' for index "[^"]*"', '') || ' '
         || regexp_replace(detail, 'tuple \(\d+,\d+\) in relation "[^"]*"', 'tuple');
END $$;
COPY (SELECT format('%s,%s', i, repeat(md5(i::text), 100)) FROM generate_series(1, 200) i) TO '/tmp/direct-too-long-3216.csv';
\! seekzstdsep convert --frame-size 65536 /tmp/direct-too-long-3216.csv
COPY (SELECT format('%s,%s', i, left(repeat(md5(i::text), 85), 2700)) FROM generate_series(1, 200) i) TO '/tmp/direct-too-long-2712.csv';
\! seekzstdsep convert --frame-size 65536 /tmp/direct-too-long-2712.csv
SELECT e AS pgb_too_long_3216_workers, e AS pgb_too_long_3216_single, e LIKE '54000 %' AS same_too_long_3216_state,
       direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-3216.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4'], true) AS ppbl_too_long_3216_workers,
       direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-3216.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1'], true) AS ppbl_too_long_3216_single
FROM direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-3216.csv', 'OUTPUT=direct.too_long_ref', 'TYPE=CSV', 'WRITER=DIRECT'], false) e;
SELECT e AS pgb_too_long_2712_workers, e AS pgb_too_long_2712_single, e LIKE '54000 %' AS same_too_long_2712_state,
       direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-2712.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4'], true) AS ppbl_too_long_2712_workers,
       direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-2712.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1'], true) AS ppbl_too_long_2712_single
FROM direct.load_error(ARRAY['INPUT=/tmp/direct-too-long-2712.csv', 'OUTPUT=direct.too_long_ref', 'TYPE=CSV', 'WRITER=DIRECT'], false) e;
SELECT (SELECT count(*) FROM direct.too_long) + (SELECT count(*) FROM direct.too_long_ref) AS bad_rows_after_failed_loads;
-- an entry of BTMaxItemSize itself (2,704 bytes) loads as pg_bulkload's
-- does, its pivots filling their slots' room
COPY (SELECT format('%s,%s', i, left(repeat(md5(i::text), 85), 2692)) FROM generate_series(1, 200) i) TO '/tmp/direct-too-long-2704.csv';
\! seekzstdsep convert --frame-size 65536 /tmp/direct-too-long-2704.csv
SELECT count AS pgb_too_long_2704_rows FROM pgbulkload.pg_bulkload(ARRAY['INPUT=/tmp/direct-too-long-2704.csv', 'OUTPUT=direct.too_long_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_too_long_2704_rows FROM ppbl.load(ARRAY['INPUT=/tmp/direct-too-long-2704.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=4']);
SELECT rows_differ AS too_long_2704_minus_ref_workers, keys_differ AS too_long_2704_keys_minus_ref_workers,
       indexes_checked = 1 AS same_too_long_2704_indexes_checked_workers,
       (SELECT max(i.itemlen) FROM generate_series(1, pg_relation_size('direct.too_long_v') / 8192 - 1) b,
               LATERAL bt_page_items('direct.too_long_v', b) i) = 2704 AS same_too_long_2704_itemlen
FROM direct.long_values_differ('direct.too_long', 'direct.too_long_ref');
TRUNCATE direct.too_long;
SELECT count AS too_long_2704_rows_single FROM ppbl.load(ARRAY['INPUT=/tmp/direct-too-long-2704.csv.seek.zst', 'OUTPUT=direct.too_long', 'TYPE=CSV', 'WRITER=DIRECT', 'PARALLEL_WORKERS=1']);
SELECT rows_differ AS too_long_2704_minus_ref_single, keys_differ AS too_long_2704_keys_minus_ref_single,
       indexes_checked = 1 AS same_too_long_2704_indexes_checked_single
FROM direct.long_values_differ('direct.too_long', 'direct.too_long_ref');
