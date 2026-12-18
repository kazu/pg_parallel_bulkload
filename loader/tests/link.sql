-- Probe for loader/src/link.rs: a column with one value in all rows but a
-- few gives coinciding pivots, so the ranges' subtrees differ in height (a
-- one-page range beside a two-level one) with empty ranges between them.
-- The joined tree must hold every row and pass amcheck's parent check.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE EXTENSION IF NOT EXISTS pageinspect;
DROP SCHEMA IF EXISTS link CASCADE;
CREATE SCHEMA link;
CREATE FUNCTION link.load(regclass, text, text, int, int, int, int, bigint)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;
CREATE TABLE link.skewed (id int, grp int);
CREATE INDEX skewed_grp ON link.skewed (grp);
COPY (SELECT i, CASE WHEN i <= 300 THEN 0 ELSE 1 END FROM generate_series(1, 200000) i)
TO '/bench-data/link-skewed.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/link-skewed.csv
BEGIN;
SELECT rows FROM link.load('link.skewed', '/bench-data/link-skewed.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
COMMIT;
SELECT count(*) AS rows, count(*) FILTER (WHERE grp = 0) AS grp0 FROM link.skewed;
SELECT level AS height FROM bt_metap('link.skewed_grp');
SELECT count(*) AS parent_check
FROM bt_index_parent_check('link.skewed_grp', heapallindexed => true, rootdescend => true);
SELECT count(*) AS grp0_by_index FROM link.skewed WHERE grp = 0;
