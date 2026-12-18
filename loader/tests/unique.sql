-- Probe for the unique check of the range path (loader/src/merge.rs,
-- runs.rs): with DUPLICATE_ERRORS = 0 two rows with the same key that
-- different workers sorted (the first and the last line of the input) meet
-- only in the merge of the runs, which must raise tuplesort's unique
-- violation; nothing is loaded.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS uniq CASCADE;
CREATE SCHEMA uniq;
CREATE FUNCTION uniq.load(regclass, text, text, int, int, int, int, bigint)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;
CREATE TABLE uniq.keyed (id int, v int);
CREATE UNIQUE INDEX keyed_id ON uniq.keyed (id);
COPY (SELECT i, i FROM generate_series(1, 200000) i UNION ALL SELECT 1, -1)
TO '/bench-data/unique-far.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 1048576 /bench-data/unique-far.csv
DO $$
BEGIN
    PERFORM uniq.load('uniq.keyed', '/bench-data/unique-far.csv.seek.zst', NULL, 4, 64, 16, 1048576, 0);
    RAISE EXCEPTION 'the duplicate across workers was not detected';
EXCEPTION WHEN unique_violation THEN
    RAISE NOTICE 'unique violation raised: %', SQLERRM;
END $$;
SELECT count(*) AS rows_after FROM uniq.keyed;
