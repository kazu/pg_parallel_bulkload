-- Probe for loader/src/sortbuf.rs and loader/src/runs.rs: the entries of
-- each B-tree index of a table, fed in a shuffled order into a small sort
-- buffer (many flushes, so many runs per range) with pivots cut from the
-- index itself, must come back from the merge of the runs in index order,
-- with every entry in the range its key belongs to; a unique index fed a
-- duplicate must raise tuplesort's error.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS runs CASCADE;
CREATE SCHEMA runs;
CREATE FUNCTION runs.roundtrip(regclass, int, int, bool)
RETURNS TABLE (index_name text, range int, runs bigint, entries bigint, in_order bool)
AS '$libdir/ppbl', 'probe_runs_roundtrip' LANGUAGE C STRICT;
CREATE FUNCTION runs.stage2(regclass, int)
RETURNS TABLE (index_name text, entries bigint, runs int,
               sort_secs float8, write_secs float8, compress_secs float8, pwrite_secs float8,
               merge_secs float8, read_secs float8, merge_build_secs float8)
AS '$libdir/ppbl', 'probe_stage2' LANGUAGE C STRICT;
CREATE FUNCTION runs.extent_boundary(regclass) RETURNS bigint
AS '$libdir/ppbl', 'probe_extent_boundary' LANGUAGE C STRICT;

CREATE TABLE runs.sample (id int, n int, t text, d numeric);
SELECT setseed(0.7);
INSERT INTO runs.sample
SELECT i, CASE WHEN i % 7 = 0 THEN NULL ELSE (random() * 1000)::int END,
       CASE WHEN i % 11 = 0 THEN NULL ELSE md5(i::text) END,
       (random() * 100000)::numeric / 7
FROM generate_series(1, 50000) i;
CREATE UNIQUE INDEX sample_id ON runs.sample (id) WITH (deduplicate_items = off);
CREATE INDEX sample_n_id ON runs.sample (n DESC NULLS FIRST, id) WITH (deduplicate_items = off);
CREATE INDEX sample_t ON runs.sample (t) WITH (deduplicate_items = off);
CREATE INDEX sample_d_t ON runs.sample (d, t DESC) WITH (deduplicate_items = off);
CHECKPOINT;

-- 4 ranges, a 64 KiB buffer: dozens of flushes per index
CREATE TEMP TABLE result AS SELECT * FROM runs.roundtrip('runs.sample', 4, 65536, false);
SELECT * FROM result ORDER BY 1, 2;
DO $$
BEGIN
    IF (SELECT count(*) FROM result) <> 4 * 4 THEN
        RAISE EXCEPTION 'runs: expected 4 ranges of 4 indexes, got % rows', (SELECT count(*) FROM result);
    END IF;
    IF EXISTS (SELECT 1 FROM result WHERE NOT in_order) THEN
        RAISE EXCEPTION 'runs: a merge did not give the index order back';
    END IF;
    IF EXISTS (SELECT index_name FROM result GROUP BY index_name HAVING sum(entries) <> 50000) THEN
        RAISE EXCEPTION 'runs: entries lost or duplicated';
    END IF;
    -- the pivots are the index's own quartiles: every range gets a quarter
    IF EXISTS (SELECT 1 FROM result WHERE index_name = 'sample_id' AND entries <> 12500) THEN
        RAISE EXCEPTION 'runs: the unique index was not cut at its quartiles';
    END IF;
    IF (SELECT min(runs) FROM result) < 2 THEN
        RAISE EXCEPTION 'runs: a 64 KiB buffer should give several runs per range';
    END IF;
END $$;
-- one range (no pivots) and one big buffer: one run per index
SELECT * FROM runs.roundtrip('runs.sample', 1, 1073741824, false) ORDER BY 1, 2;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM runs.roundtrip('runs.sample', 1, 1073741824, false)
               WHERE NOT in_order OR runs <> 1 OR entries <> 50000 OR range <> 0) THEN
        RAISE EXCEPTION 'runs: one range and one buffer should give one run';
    END IF;
END $$;
-- a duplicate on the unique index: tuplesort's error, inside the buffer
-- (one range, one buffer) and across runs (4 ranges, small buffers)
DO $$
BEGIN
    PERFORM runs.roundtrip('runs.sample', 1, 1073741824, true);
    RAISE EXCEPTION 'runs: a duplicate inside one buffer was not caught';
EXCEPTION WHEN unique_violation THEN
    RAISE NOTICE 'runs: in-buffer duplicate caught: %', SQLERRM;
END $$;
DO $$
BEGIN
    PERFORM runs.roundtrip('runs.sample', 4, 65536, true);
    RAISE EXCEPTION 'runs: a duplicate across runs was not caught';
EXCEPTION WHEN unique_violation THEN
    RAISE NOTICE 'runs: cross-run duplicate caught: %', SQLERRM;
END $$;
-- the run files count under temp_file_limit as fd.c's temporary files do
SET temp_file_limit = '64kB';
DO $$
BEGIN
    PERFORM runs.roundtrip('runs.sample', 4, 65536, false);
    RAISE EXCEPTION 'runs: temp_file_limit did not stop the run files';
EXCEPTION WHEN configuration_limit_exceeded THEN
    RAISE NOTICE 'runs: temp_file_limit: %', SQLERRM;
END $$;
RESET temp_file_limit;
-- and a probe's run directory goes with it, the ERRORs above included
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_ls_dir('base/pgsql_tmp', true, false) AS f
               WHERE f LIKE 'pgsql_tmp%.ppbl%') THEN
        RAISE EXCEPTION 'runs: a run directory was left in base/pgsql_tmp';
    END IF;
END $$;
-- index pages written in one batch across a 1 GB segment boundary (step 17's
-- 1 GiB load found smgrwritev refusing such a batch); the index gets a new,
-- sparse file for it, rolled back here
BEGIN;
SELECT runs.extent_boundary('runs.sample') >= 131072 + 16 AS crossed \gset
ROLLBACK;
\if :crossed
\else
\warn runs: a batch of pages across the segment boundary was not written
\quit 3
\endif
-- the stage-2 cost probe (notes/T5.md 10, step 14): 4 runs per index; every
-- index is rebuilt in place and must read back whole and in order
CREATE TEMP TABLE costs AS SELECT * FROM runs.stage2('runs.sample', 4);
SELECT index_name, entries, runs FROM costs ORDER BY 1;
DO $$
BEGIN
    IF (SELECT count(*) FROM costs) <> 4 THEN
        RAISE EXCEPTION 'stage2: expected 4 indexes, got %', (SELECT count(*) FROM costs);
    END IF;
    IF EXISTS (SELECT 1 FROM costs WHERE entries <> 50000 OR runs <> 4) THEN
        RAISE EXCEPTION 'stage2: entries or runs off';
    END IF;
    IF EXISTS (SELECT 1 FROM costs WHERE sort_secs <= 0 OR write_secs <= 0 OR compress_secs <= 0
               OR pwrite_secs <= 0 OR merge_secs <= 0 OR read_secs <= 0 OR merge_build_secs <= 0
               OR compress_secs + pwrite_secs > write_secs OR read_secs > merge_secs) THEN
        RAISE EXCEPTION 'stage2: a time was not measured';
    END IF;
    IF EXISTS (SELECT 1 FROM runs.roundtrip('runs.sample', 1, 1073741824, false)
               WHERE NOT in_order OR entries <> 50000) THEN
        RAISE EXCEPTION 'stage2: a rebuilt index does not read back in order';
    END IF;
END $$;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
DO $$
DECLARE
    by_index bigint;
BEGIN
    SELECT count(*) INTO by_index FROM runs.sample WHERE id BETWEEN 100 AND 40000;
    IF by_index <> 39901 THEN
        RAISE EXCEPTION 'stage2: the rebuilt unique index finds % rows of 39901', by_index;
    END IF;
    SELECT count(*) INTO by_index FROM runs.sample WHERE t < 'c';
    IF by_index <> (SELECT count(*) FROM runs.sample WHERE md5(id::text) < 'c' AND id % 11 <> 0) THEN
        RAISE EXCEPTION 'stage2: the rebuilt text index disagrees with the table';
    END IF;
END $$;
RESET enable_seqscan;
RESET enable_bitmapscan;

-- A first column passed by value holding both 0 and NULL, in an index whose
-- keys the memcomparable form cannot sort (an ICU text after it): an entry
-- keeps NULL as a 0 Datum and tells it from 0 by the tuple
-- (keycmp::Entry::first); the merged runs must give the index order back.
CREATE COLLATION runs.icu (provider = icu, locale = 'und');
CREATE TABLE runs.zero (n int, t text);
INSERT INTO runs.zero
SELECT CASE i % 3 WHEN 0 THEN NULL WHEN 1 THEN 0 ELSE i % 5 END, md5(i::text)
FROM generate_series(1, 20000) i;
CREATE INDEX zero_n_t ON runs.zero (n, t COLLATE runs.icu) WITH (deduplicate_items = off);
CHECKPOINT;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM runs.roundtrip('runs.zero', 4, 65536, false) WHERE NOT in_order) THEN
        RAISE EXCEPTION 'runs: 0 and NULL in a first column passed by value left the index order';
    END IF;
    RAISE NOTICE 'runs: 0 and NULL in a first column passed by value keep the index order';
END $$;
