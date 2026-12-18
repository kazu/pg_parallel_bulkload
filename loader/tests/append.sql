-- Probe for the append path of loader/src/merge.rs: a table that already
-- holds rows is loaded again, so every range's job merges its runs with the
-- old index's leaves between its pivots.  The index is on (a, b) with many
-- rows per a, so the old tree's separators are truncated to a alone and a
-- job descending with a pivot (a, b) lands pages below it: the entries under
-- the pivot must be skipped across pages (notes/T5.md 11.3 4).  The joined
-- tree must hold the old and the new rows and pass amcheck's parent check.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS append CASCADE;
CREATE SCHEMA append;
CREATE EXTENSION IF NOT EXISTS pageinspect;
CREATE FUNCTION append.load(regclass, text, text, int, int, int, int, bigint)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;
CREATE TABLE append.pairs (a int, b int, tag text);
INSERT INTO append.pairs SELECT a, b, 'old' FROM generate_series(1, 4) a, generate_series(1, 20000) b;
CREATE INDEX pairs_ab ON append.pairs (a, b);
COPY (SELECT a, b, 'new' FROM generate_series(1, 4) a, generate_series(1, 20000) b)
TO '/bench-data/append-pairs.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/append-pairs.csv
BEGIN;
SELECT rows FROM append.load('append.pairs', '/bench-data/append-pairs.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
COMMIT;
SELECT count(*) AS rows, count(*) FILTER (WHERE tag = 'old') AS old_rows FROM append.pairs;
SELECT count(*) AS parent_check
FROM bt_index_parent_check('append.pairs_ab', heapallindexed => true, rootdescend => true);
SET enable_seqscan = off;
SELECT (SELECT count(*) FROM append.pairs WHERE a = 2 AND b BETWEEN 100 AND 199) AS a2_by_index,
       (SELECT count(*) FROM append.pairs WHERE a = 4 AND b > 19990) AS a4_tail_by_index,
       (SELECT count(*) FROM append.pairs WHERE a = 1 AND tag = 'old') AS a1_old_by_index;
RESET enable_seqscan;
-- an old index deduplicated into posting lists by the inserts (a low-cardinality
-- key; a dedup pass makes lists up to half BTMaxItemSize, larger than a sort
-- build's): its leaf items go through the merge's deduplication like a page's
-- items go through _bt_dedup_pass, and sort among the new entries by their
-- first heap TID
CREATE TABLE append.buckets (id int, bucket int, tag text);
CREATE INDEX buckets_bucket ON append.buckets (bucket);
INSERT INTO append.buckets SELECT g, g % 10, 'old' FROM generate_series(1, 100000) g;
SELECT count(*) > 0 AS old_index_has_posting_lists
FROM bt_page_items(get_raw_page('append.buckets_bucket', 1)) WHERE htid IS NOT NULL AND tids IS NOT NULL;
COPY (SELECT g, g % 10, 'new' FROM generate_series(100001, 200000) g)
TO '/bench-data/append-buckets.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/append-buckets.csv
BEGIN;
SELECT rows FROM append.load('append.buckets', '/bench-data/append-buckets.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
COMMIT;
SELECT count(*) AS bucket_rows, count(*) FILTER (WHERE tag = 'old') AS bucket_old_rows FROM append.buckets;
SELECT count(*) AS bucket_parent_check
FROM bt_index_parent_check('append.buckets_bucket', heapallindexed => true, rootdescend => true);
SET enable_seqscan = off;
SELECT (SELECT count(*) FROM append.buckets WHERE bucket = 3) AS bucket3_by_index,
       (SELECT count(*) FROM append.buckets WHERE bucket = 9 AND tag = 'new') AS bucket9_new_by_index;
RESET enable_seqscan;
