-- Probe for loader/src/pg/locale.rs and keycmp.rs (notes/T5.md 8): text
-- columns under ICU collations get a sort key per entry and are compared by
-- bytes.  The indexes a 4-worker load builds must (a) pass amcheck's parent
-- check (every page in _bt_compare's order, PostgreSQL's own comparison),
-- (b) give the same order as ORDER BY ... COLLATE over a seqscan, and (c) a
-- unique index under a case-insensitive (nondeterministic) collation must
-- reject 'a' with 'A' as PostgreSQL does, while a deterministic one keeps both.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS coll CASCADE;
CREATE SCHEMA coll;
CREATE FUNCTION coll.load(regclass, text, text, int, int, int, int, bigint)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;
CREATE COLLATION coll.und (provider = icu, locale = 'und');
CREATE COLLATION coll.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE coll.words (id int, w text COLLATE coll.und, c text COLLATE coll.ci, b char(12) COLLATE coll.und);
CREATE INDEX words_w ON coll.words (w);
CREATE INDEX words_c ON coll.words (c);
CREATE INDEX words_b ON coll.words (b);
CREATE INDEX words_wc ON coll.words (w DESC, c);
-- case, accents (composed and decomposed), ligatures, the same word many times, NULLs
COPY (
    SELECT i,
           CASE WHEN i % 97 = 0 THEN NULL ELSE word END,
           CASE WHEN i % 89 = 0 THEN NULL ELSE word END,
           CASE WHEN i % 83 = 0 THEN NULL ELSE word END
    FROM (SELECT i,
                 (ARRAY['apple', 'Apple', 'APPLE', 'äpfel', 'Äpfel', 'a' || chr(776) || 'pfel', 'straße', 'STRASSE', 'strasse',
                        'résumé', 'resume', 'Résumé', 'ﬁle', 'file', 'FILE', 'zebra', 'Zebra', 'éclair', 'eclair', 'Eclair'])[1 + (i * 7919) % 20]
                 || CASE WHEN i % 3 = 0 THEN '' ELSE ' ' || (i % 1000)::text END AS word
          FROM generate_series(1, 60000) i) s
) TO '/bench-data/collate-words.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/collate-words.csv
BEGIN;
SELECT rows FROM coll.load('coll.words', '/bench-data/collate-words.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
COMMIT;
SELECT c.relname,
       (SELECT count(*) FROM bt_index_parent_check(c.oid, heapallindexed => true, rootdescend => true)) AS parent_check
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
WHERE i.indrelid = 'coll.words'::regclass ORDER BY c.relname;
-- the index's order against the seqscan's ORDER BY: the id sequences must match
DO $$
DECLARE
    by_index int[];
    by_sort int[];
BEGIN
    SET LOCAL enable_seqscan = off;
    SET LOCAL enable_bitmapscan = off;
    SELECT array_agg(id) INTO by_index FROM (SELECT id FROM coll.words WHERE w IS NOT NULL ORDER BY w, ctid) s;
    SET LOCAL enable_seqscan = on;
    SET LOCAL enable_indexscan = off;
    SELECT array_agg(id) INTO by_sort FROM (SELECT id FROM coll.words WHERE w IS NOT NULL ORDER BY w COLLATE coll.und, ctid) s;
    IF by_index IS DISTINCT FROM by_sort THEN
        RAISE EXCEPTION 'collate: the und index orders differently from ORDER BY';
    END IF;
    SET LOCAL enable_indexscan = on;
    SET LOCAL enable_seqscan = off;
    SELECT array_agg(id) INTO by_index FROM (SELECT id FROM coll.words WHERE c IS NOT NULL ORDER BY c, ctid) s;
    SET LOCAL enable_seqscan = on;
    SET LOCAL enable_indexscan = off;
    SELECT array_agg(id) INTO by_sort FROM (SELECT id FROM coll.words WHERE c IS NOT NULL ORDER BY c COLLATE coll.ci, ctid) s;
    IF by_index IS DISTINCT FROM by_sort THEN
        RAISE EXCEPTION 'collate: the ci index orders differently from ORDER BY';
    END IF;
END $$;
SELECT count(*) AS rows, count(DISTINCT c) AS distinct_ci, count(DISTINCT w) AS distinct_und FROM coll.words;
-- unique: 'a' against 'A' is a duplicate under ci, not under und
CREATE TABLE coll.uniq (id int, w text COLLATE coll.und, c text COLLATE coll.ci);
CREATE UNIQUE INDEX uniq_w ON coll.uniq (w);
COPY (SELECT i, 'word' || i, 'word' || i FROM generate_series(1, 1000) i UNION ALL SELECT 1001, 'WORD1', 'other') TO '/bench-data/collate-uniq.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/collate-uniq.csv
BEGIN;
SELECT rows FROM coll.load('coll.uniq', '/bench-data/collate-uniq.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
COMMIT;
SELECT count(*) AS und_rows FROM coll.uniq;
TRUNCATE coll.uniq;
DROP INDEX coll.uniq_w;
CREATE UNIQUE INDEX uniq_c ON coll.uniq (c);
COPY (SELECT i, 'word' || i, 'word' || i FROM generate_series(1, 1000) i UNION ALL SELECT 1001, 'other', 'WORD1') TO '/bench-data/collate-uniq.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/collate-uniq.csv
DO $$
BEGIN
    PERFORM coll.load('coll.uniq', '/bench-data/collate-uniq.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
    RAISE EXCEPTION 'collate: WORD1 and word1 were not a duplicate under the ci collation';
EXCEPTION WHEN unique_violation THEN
    RAISE NOTICE 'unique violation raised: %', SQLERRM;
END $$;
SELECT count(*) AS ci_rows_after FROM coll.uniq;
