-- Probe for loader/src/keycmp.rs: KeyCompare must order B-tree entries as the
-- index does (PostgreSQL's own SortSupport comparators, the index's DESC and
-- NULLS FIRST, ties broken by the heap TID).  The leaf entries of every index
-- of the table are read in index order, shuffled and sorted again with
-- KeyCompare; the result must be the index order, for every index.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS keycmp CASCADE;
CREATE SCHEMA keycmp;
CREATE FUNCTION keycmp.index_order(regclass)
RETURNS TABLE (index_name text, entries bigint, same_order bool)
AS '$libdir/ppbl', 'probe_index_order' LANGUAGE C STRICT;
CREATE COLLATION keycmp.icu (provider = icu, locale = 'und');

CREATE TABLE keycmp.sample (
    id int, n int, t text, c text COLLATE "C", i text COLLATE keycmp.icu,
    d numeric, ts timestamptz, u uuid, b bytea);
SELECT setseed(0.42);
INSERT INTO keycmp.sample
SELECT i,
       CASE WHEN i % 7 = 0 THEN NULL ELSE (random() * 1000)::int END,
       CASE i % 4 WHEN 0 THEN NULL WHEN 1 THEN upper(md5(i::text)) WHEN 2 THEN md5(i::text)
                  ELSE initcap(md5((i % 500)::text)) END,
       CASE WHEN i % 5 = 0 THEN NULL ELSE chr(65 + i % 26) || chr(97 + i % 23) || (i % 300)::text END,
       CASE i % 6 WHEN 0 THEN NULL WHEN 1 THEN 'Straße' || (i % 40) WHEN 2 THEN 'strasse' || (i % 40)
                  WHEN 3 THEN 'Æble' || (i % 40) WHEN 4 THEN 'aeble' || (i % 40) ELSE 'ÀBLE' || (i % 40) END,
       CASE WHEN i % 9 = 0 THEN NULL ELSE (random() * 100000)::numeric / 7 END,
       timestamptz '2026-01-01' + (random() * 365)::int * interval '1 day' + (i % 13) * interval '1 hour',
       CASE WHEN i % 8 = 0 THEN NULL ELSE md5(i::text)::uuid END,
       CASE WHEN i % 10 = 0 THEN NULL ELSE decode(md5((i % 700)::text), 'hex') END
FROM generate_series(1, 20000) i;

CREATE INDEX ON keycmp.sample (n) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (n DESC NULLS FIRST, id) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (t) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (c DESC, n NULLS FIRST) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (i, id DESC) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (d, ts DESC) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (u) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (b) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (lower(t), (n % 10)) WITH (deduplicate_items = off);
CREATE INDEX ON keycmp.sample (n) INCLUDE (t, c) WITH (deduplicate_items = off);
-- the entries are read from the data file: write the index pages out first
CHECKPOINT;

SELECT * FROM keycmp.index_order('keycmp.sample') ORDER BY 1;
DO $$
BEGIN
    IF (SELECT count(*) FROM keycmp.index_order('keycmp.sample')) <> 10 THEN
        RAISE EXCEPTION 'keycmp: not every index was checked';
    END IF;
    IF EXISTS (SELECT 1 FROM keycmp.index_order('keycmp.sample') WHERE NOT same_order OR entries = 0) THEN
        RAISE EXCEPTION 'keycmp: KeyCompare sorted an index differently from the index';
    END IF;
END $$;
