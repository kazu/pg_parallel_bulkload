-- Probe for loader/src/sample.rs: the range pivots sampled from a CSV file
-- must split each B-tree index of the table into M near-equal ranges.  The
-- same file is COPY'd into a table with the indexes of interest; for every
-- pivot k of every index, the share of the index's entries below it must be
-- close to k / M, the pivots must round-trip through the shared area, and the
-- same seed must give the same pivots.
\set ON_ERROR_STOP on
\set path '/bench-data/sample-input.seek.zst'
\set plain '/bench-data/sample-input.data'
DROP SCHEMA IF EXISTS sample CASCADE;
CREATE SCHEMA sample;
CREATE FUNCTION sample.boundaries(regclass, text, int, bigint, bigint)
RETURNS TABLE (index_name text, k int, pivot bytea, round_trip bool)
AS '$libdir/ppbl', 'probe_sample_boundaries' LANGUAGE C STRICT;
CREATE FUNCTION sample.below(regclass, text, bytea)
RETURNS TABLE (below bigint, total bigint)
AS '$libdir/ppbl', 'probe_fraction_below' LANGUAGE C STRICT;

CREATE TABLE sample.ref (
    id bigint PRIMARY KEY,
    observed_at timestamp NOT NULL,
    label text NOT NULL,
    bucket integer NOT NULL
);
COPY sample.ref FROM :'plain' WITH (FORMAT csv);
CREATE INDEX ref_time ON sample.ref (observed_at);
CREATE INDEX ref_time_desc ON sample.ref (observed_at DESC);
CREATE INDEX ref_label ON sample.ref (label);
CREATE INDEX ref_bucket_time ON sample.ref (bucket, observed_at);
CREATE INDEX ref_lower_label ON sample.ref (lower(label));
CREATE INDEX ref_partial ON sample.ref (id) WHERE bucket < 48;
CREATE INDEX ref_include ON sample.ref (bucket) INCLUDE (label);
-- the entries are counted from the data files: write the index pages out first
CHECKPOINT;

CREATE TEMP TABLE pivots AS SELECT * FROM sample.boundaries('sample.ref', :'path', 4, 1, 0);
CREATE TEMP TABLE shares AS
SELECT index_name, k, round_trip, b.total, b.below::float8 / b.total AS share
FROM pivots, LATERAL sample.below('sample.ref', index_name, pivot) b;
SELECT index_name, k, round_trip, total, round(share::numeric, 3) AS share FROM shares ORDER BY 1, 2;
DO $$
BEGIN
    IF (SELECT count(*) FROM shares) <> 8 * 3 THEN
        RAISE EXCEPTION 'sample: expected 3 pivots for each of 8 indexes, got %', (SELECT count(*) FROM shares);
    END IF;
    IF EXISTS (SELECT 1 FROM shares WHERE NOT round_trip) THEN
        RAISE EXCEPTION 'sample: a pivot did not round-trip through the shared area';
    END IF;
    IF EXISTS (SELECT 1 FROM shares WHERE abs(share - k / 4.0) > 0.12) THEN
        RAISE EXCEPTION 'sample: a pivot is off its quantile: %',
            (SELECT string_agg(format('%s/%s=%s', index_name, k, round(share::numeric, 3)), ', ')
             FROM shares WHERE abs(share - k / 4.0) > 0.12);
    END IF;
END $$;

-- the same seed gives the same pivots; one range, an empty input and a
-- missing file give none
SELECT count(*) AS same_seed_differences
FROM sample.boundaries('sample.ref', :'path', 4, 7, 0) a
FULL JOIN sample.boundaries('sample.ref', :'path', 4, 7, 0) b USING (index_name, k)
WHERE a.pivot IS DISTINCT FROM b.pivot;
SELECT count(*) AS one_range_pivots FROM sample.boundaries('sample.ref', :'path', 1, 1, 0);
SELECT count(*) AS empty_input_pivots FROM sample.boundaries('sample.ref', '/dev/null', 4, 1, 0);
SELECT count(*) AS missing_file_pivots FROM sample.boundaries('sample.ref', '/bench-data/no-such-file', 4, 1, 0);
-- (psql variables do not reach a dollar-quoted body: the path is spelled out)
DO $$
BEGIN
    IF (SELECT count(*) FROM sample.boundaries('sample.ref', '/bench-data/sample-input.seek.zst', 4, 7, 0) a
        FULL JOIN sample.boundaries('sample.ref', '/bench-data/sample-input.seek.zst', 4, 7, 0) b USING (index_name, k)
        WHERE a.pivot IS DISTINCT FROM b.pivot) <> 0 THEN
        RAISE EXCEPTION 'sample: the same seed gave different pivots';
    END IF;
    IF (SELECT count(*) FROM sample.boundaries('sample.ref', '/bench-data/sample-input.seek.zst', 1, 1, 0)) <> 0
       OR (SELECT count(*) FROM sample.boundaries('sample.ref', '/dev/null', 4, 1, 0)) <> 0
       OR (SELECT count(*) FROM sample.boundaries('sample.ref', '/bench-data/no-such-file', 4, 1, 0)) <> 0 THEN
        RAISE EXCEPTION 'sample: pivots where there should be none';
    END IF;
END $$;

-- the ranges cut by a capacity (MERGE_RANGE_BYTES, notes/T5.md 3 5a): with
-- 2 MiB a range each index gets the ranges its own bytes fill, at least the
-- 4 asked for here (a load asks for none), so the indexes differ; the
-- pivots still at their quantiles
CREATE TEMP TABLE capped AS
SELECT index_name, k, b.below::float8 / b.total AS share,
       max(k) OVER (PARTITION BY index_name) + 1 AS r
FROM sample.boundaries('sample.ref', :'path', 4, 1, 2097152) p,
     LATERAL sample.below('sample.ref', index_name, pivot) b;
SELECT index_name, r, count(*) AS pivots FROM capped GROUP BY 1, 2 ORDER BY 1;
-- the same sample asking for no ranges: an index's own count, 1 for none
CREATE TEMP TABLE own AS
SELECT index_name, max(k) + 1 AS r
FROM sample.boundaries('sample.ref', :'path', 1, 1, 2097152) GROUP BY 1;
DO $$
BEGIN
    IF (SELECT min(r) FROM capped) < 4 OR (SELECT max(r) FROM capped) <= 4
       OR (SELECT count(DISTINCT r) FROM capped) < 2 THEN
        RAISE EXCEPTION 'sample: a 2 MiB capacity should cut each index into its own count of ranges, got %',
            (SELECT string_agg(DISTINCT r::text, ',') FROM capped);
    END IF;
    IF EXISTS (SELECT 1 FROM (SELECT DISTINCT index_name, r FROM capped) c
               LEFT JOIN own o USING (index_name)
               WHERE c.r <> greatest(coalesce(o.r, 1), 4)) THEN
        RAISE EXCEPTION 'sample: the ranges asked for should only raise an index''s own count';
    END IF;
    IF EXISTS (SELECT 1 FROM capped WHERE abs(share - k::float8 / r) > 0.12) THEN
        RAISE EXCEPTION 'sample: a capped pivot is off its quantile: %',
            (SELECT string_agg(format('%s/%s=%s', index_name, k, round(share::numeric, 3)), ', ')
             FROM capped WHERE abs(share - k::float8 / r) > 0.12);
    END IF;
END $$;

-- a load cut into ranges whose last ranges get no entries: LIMIT stops the
-- input at the first 1000 ids, while the pivots come from samples across
-- the whole input; every index still one B-tree, its rows COPY's first 1000
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE FUNCTION sample.load(IN options text[], OUT skip bigint, OUT count bigint, OUT parse_errors bigint,
                            OUT duplicate_new bigint, OUT duplicate_old bigint,
                            OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
CREATE TABLE sample.limited (LIKE sample.ref INCLUDING INDEXES);
DO $$
DECLARE
    i regclass;
    n bigint;
BEGIN
    SELECT count INTO n FROM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                                               'TYPE=CSV', 'LIMIT=1000', 'MERGE_RANGE_BYTES=1048576',
                                               'PARALLEL_WORKERS=4']);
    IF n <> 1000
       OR EXISTS (SELECT * FROM sample.limited EXCEPT ALL SELECT * FROM sample.ref WHERE id <= 1000)
       OR EXISTS (SELECT * FROM sample.ref WHERE id <= 1000 EXCEPT ALL SELECT * FROM sample.limited) THEN
        RAISE EXCEPTION 'sample: a load with LIMIT=1000 has other rows than COPY''s first 1000 (%)', n;
    END IF;
    FOR i IN SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'sample.limited'::regclass LOOP
        PERFORM bt_index_parent_check(i, heapallindexed => true, rootdescend => true);
    END LOOP;
    RAISE NOTICE 'sample: a load whose last ranges are empty: % rows, its indexes checked', n;
END $$;

-- RUN_DIR: the runs in a directory of one's own (made when it is missing),
-- gone with the load; the rows and the indexes as without it
\! rm -rf /tmp/ppbl-run-dir-test
TRUNCATE sample.limited;
DO $$
DECLARE
    i regclass;
    n bigint;
BEGIN
    SELECT count INTO n FROM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                                               'TYPE=CSV', 'LIMIT=1000', 'MERGE_RANGE_BYTES=1048576',
                                               'PARALLEL_WORKERS=4', 'RUN_DIR=/tmp/ppbl-run-dir-test']);
    IF n <> 1000
       OR EXISTS (SELECT * FROM sample.limited EXCEPT ALL SELECT * FROM sample.ref WHERE id <= 1000)
       OR EXISTS (SELECT * FROM sample.ref WHERE id <= 1000 EXCEPT ALL SELECT * FROM sample.limited) THEN
        RAISE EXCEPTION 'sample: a load with RUN_DIR has other rows than COPY''s first 1000 (%)', n;
    END IF;
    FOR i IN SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'sample.limited'::regclass LOOP
        PERFORM bt_index_parent_check(i, heapallindexed => true, rootdescend => true);
    END LOOP;
    -- made by the load (it did not exist), and nothing left in it
    IF EXISTS (SELECT 1 FROM pg_ls_dir('/tmp/ppbl-run-dir-test') AS f) THEN
        RAISE EXCEPTION 'sample: RUN_DIR keeps % after the load',
            (SELECT string_agg(f, ', ') FROM pg_ls_dir('/tmp/ppbl-run-dir-test') AS f);
    END IF;
    RAISE NOTICE 'sample: a load with RUN_DIR: % rows, its indexes checked, nothing left', n;
END $$;
-- RUN_REMOVE = END (MERGED is the default): the run directory removed at
-- the load's end, by the pool and by a single process; the rows and the
-- indexes as with MERGED
DO $$
DECLARE
    i regclass;
    n bigint;
    w int;
BEGIN
    FOREACH w IN ARRAY ARRAY[1, 4] LOOP
        TRUNCATE sample.limited;
        SELECT count INTO n FROM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                                                   'TYPE=CSV', 'LIMIT=1000', 'MERGE_RANGE_BYTES=1048576',
                                                   'PARALLEL_WORKERS=' || w, 'RUN_DIR=/tmp/ppbl-run-dir-test',
                                                   'RUN_REMOVE=end']);
        IF n <> 1000
           OR EXISTS (SELECT * FROM sample.limited EXCEPT ALL SELECT * FROM sample.ref WHERE id <= 1000)
           OR EXISTS (SELECT * FROM sample.ref WHERE id <= 1000 EXCEPT ALL SELECT * FROM sample.limited) THEN
            RAISE EXCEPTION 'sample: RUN_REMOVE=END with % workers has other rows than COPY''s first 1000 (%)', w, n;
        END IF;
        FOR i IN SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'sample.limited'::regclass LOOP
            PERFORM bt_index_parent_check(i, heapallindexed => true, rootdescend => true);
        END LOOP;
        IF EXISTS (SELECT 1 FROM pg_ls_dir('/tmp/ppbl-run-dir-test') AS f) THEN
            RAISE EXCEPTION 'sample: RUN_REMOVE=END with % workers keeps %', w,
                (SELECT string_agg(f, ', ') FROM pg_ls_dir('/tmp/ppbl-run-dir-test') AS f);
        END IF;
    END LOOP;
    RAISE NOTICE 'sample: RUN_REMOVE=END with 1 and 4 workers: indexes checked, nothing left';
END $$;
DO $$
BEGIN
    PERFORM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                              'TYPE=CSV', 'LIMIT=10', 'RUN_REMOVE=merge']);
    RAISE EXCEPTION 'sample: RUN_REMOVE took "merge"';
EXCEPTION WHEN invalid_parameter_value THEN
    RAISE NOTICE 'sample: RUN_REMOVE refused: %', SQLERRM;
END $$;
-- a pool load ended by an ERROR while its workers write their runs leaves
-- nothing in RUN_DIR, and the run files it removes are logged and counted
-- in the database's statistics as fd.c's temporary files are
CREATE FUNCTION sample.fail_late(bigint, timestamp, text, integer) RETURNS sample.limited
LANGUAGE plpgsql PARALLEL SAFE AS $$
BEGIN
    IF $1 = 200000 THEN
        -- not a parse error, which the load would skip
        RAISE EXCEPTION 'sample: failed by the filter' USING ERRCODE = 'query_canceled';
    END IF;
    RETURN ($1, $2, $3, $4);
END $$;
\! rm -rf /tmp/ppbl-run-dir-error
TRUNCATE sample.limited;
CREATE TEMP TABLE temp_before AS
    SELECT temp_files, temp_bytes FROM pg_stat_database WHERE datname = current_database();
SET log_temp_files = 0;
SET client_min_messages = log;
DO $$
BEGIN
    PERFORM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited', 'TYPE=CSV',
                              'FILTER=sample.fail_late(bigint,timestamp,text,integer)',
                              'PARALLEL_WORKERS=4', 'RUN_RECORDS=1',
                              'RUN_DIR=/tmp/ppbl-run-dir-error']);
    RAISE EXCEPTION 'sample: the filter did not end the load';
EXCEPTION WHEN query_canceled THEN
    RAISE NOTICE 'sample: a pool load ended by an ERROR: %', SQLERRM;
END $$;
RESET client_min_messages;
RESET log_temp_files;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_ls_dir('/tmp/ppbl-run-dir-error') AS f) THEN
        RAISE EXCEPTION 'sample: a pool load ended by an ERROR left %',
            (SELECT string_agg(f, ', ') FROM pg_ls_dir('/tmp/ppbl-run-dir-error') AS f);
    END IF;
    IF (SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database())
       <= (SELECT temp_bytes FROM temp_before) THEN
        RAISE EXCEPTION 'sample: the run files removed are not in pg_stat_database';
    END IF;
    RAISE NOTICE 'sample: a pool load ended by an ERROR left nothing, its run files counted';
END $$;
-- a load ended by a FATAL (pg_terminate_backend) once its run files are
-- written leaves nothing in RUN_DIR either, the pool's and a single
-- process's: the load runs in a session of its own, held at one row.  The
-- shell that starts it is left to PID 1, the postmaster in the container,
-- which takes an exit other than 0 of a child it does not know for a crash:
-- its psql, cut off, exits 2, so the shell exits 0
CREATE FUNCTION sample.hold_late(bigint, timestamp, text, integer) RETURNS sample.limited
LANGUAGE plpgsql PARALLEL SAFE AS $$
BEGIN
    IF $1 = 200000 THEN
        PERFORM pg_sleep(3);
    END IF;
    RETURN ($1, $2, $3, $4);
END $$;
CREATE PROCEDURE sample.terminate_held_load(dir text) LANGUAGE plpgsql AS $$
DECLARE
    files bigint;
BEGIN
    -- the load's run files written (in its directory under dir)
    FOR i IN 1..6000 LOOP
        SELECT count(*) INTO files FROM pg_ls_dir(dir, true, false) AS d,
            LATERAL pg_ls_dir(dir || '/' || d, true, false) AS f;
        EXIT WHEN files > 0;
        PERFORM pg_sleep(0.01);
    END LOOP;
    IF files = 0 THEN
        RAISE EXCEPTION 'sample: the held load wrote no run file in %', dir;
    END IF;
    PERFORM pg_terminate_backend(pid, 10000) FROM pg_stat_activity
        WHERE application_name = 'ppbl-held' AND backend_type = 'client backend';
    IF EXISTS (SELECT 1 FROM pg_ls_dir(dir) AS f) THEN
        RAISE EXCEPTION 'sample: a load ended by a FATAL left %',
            (SELECT string_agg(f, ', ') FROM pg_ls_dir(dir) AS f);
    END IF;
    RAISE NOTICE 'sample: a load ended by a FATAL after % run files left nothing', files;
END $$;
TRUNCATE sample.limited;
\! rm -rf /tmp/ppbl-run-dir-fatal
\! (PGAPPNAME=ppbl-held psql -X -d postgres -c "SELECT sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited', 'TYPE=CSV', 'FILTER=sample.hold_late(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=4', 'RUN_RECORDS=1', 'RUN_DIR=/tmp/ppbl-run-dir-fatal'])" > /tmp/ppbl-held-pool.log 2>&1 || true) &
CALL sample.terminate_held_load('/tmp/ppbl-run-dir-fatal');
-- as pg_bulkload's (DirectWriterClose is not reached), the loadstatus of a
-- load ended by a FATAL is left for pg_bulkload -r: removed, the table truncated
\! rm -f "$(psql -X -Atc 'show data_directory')"/pg_bulkload/*.loadstatus
TRUNCATE sample.limited;
\! (PGAPPNAME=ppbl-held psql -X -d postgres -c "SELECT sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited', 'TYPE=CSV', 'FILTER=sample.hold_late(bigint,timestamp,text,integer)', 'PARALLEL_WORKERS=1', 'RUN_RECORDS=1', 'RUN_DIR=/tmp/ppbl-run-dir-fatal'])" > /tmp/ppbl-held-single.log 2>&1 || true) &
CALL sample.terminate_held_load('/tmp/ppbl-run-dir-fatal');
\! rm -f "$(psql -X -Atc 'show data_directory')"/pg_bulkload/*.loadstatus
-- a RUN_DIR whose load directory's path does not fit the shared area is
-- refused, as invalid_parameter_value
\! d=/tmp/ppbl-run-dir-long; for c in a b c d e; do d=$d/$(printf '%0200d' 0 | tr 0 $c); done; mkdir -p "$d"
DO $$
BEGIN
    PERFORM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                              'TYPE=CSV', 'LIMIT=10', 'RUN_DIR=/tmp/ppbl-run-dir-long/' || repeat('a', 200)
                              || '/' || repeat('b', 200) || '/' || repeat('c', 200) || '/' || repeat('d', 200)
                              || '/' || repeat('e', 200)]);
    RAISE EXCEPTION 'sample: a too long RUN_DIR was taken';
EXCEPTION WHEN invalid_parameter_value THEN
    RAISE NOTICE 'sample: a too long RUN_DIR refused: %', left(SQLERRM, 30);
END $$;
\! rm -rf /tmp/ppbl-run-dir-long
-- the pool's run files count under temp_file_limit too: a load past it ends
-- in configuration_limit_exceeded, and its run directory goes with the ERROR
\! rm -rf /tmp/ppbl-run-dir-limit
SET temp_file_limit = '64kB';
DO $$
BEGIN
    PERFORM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                              'TYPE=CSV', 'LIMIT=100000', 'MERGE_RANGE_BYTES=1048576',
                              'PARALLEL_WORKERS=4', 'RUN_DIR=/tmp/ppbl-run-dir-limit']);
    RAISE EXCEPTION 'sample: temp_file_limit did not stop the pool''s run files';
EXCEPTION WHEN configuration_limit_exceeded THEN
    RAISE NOTICE 'sample: the pool past temp_file_limit: %', SQLERRM;
END $$;
RESET temp_file_limit;
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_ls_dir('/tmp/ppbl-run-dir-limit') AS f) THEN
        RAISE EXCEPTION 'sample: the pool past temp_file_limit left %',
            (SELECT string_agg(f, ', ') FROM pg_ls_dir('/tmp/ppbl-run-dir-limit') AS f);
    END IF;
END $$;
\! rm -rf /tmp/ppbl-run-dir-limit

-- RUN_COMPRESSION_LEVEL: the runs at a low and a high zstd level, the rows
-- and the indexes as without it; a value past an i32 is refused
DO $$
DECLARE
    level text;
    i regclass;
    n bigint;
BEGIN
    FOREACH level IN ARRAY ARRAY['-5', '19'] LOOP
        TRUNCATE sample.limited;
        SELECT count INTO n FROM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                                                   'TYPE=CSV', 'LIMIT=1000', 'MERGE_RANGE_BYTES=1048576',
                                                   'PARALLEL_WORKERS=4', 'RUN_COMPRESSION_LEVEL=' || level]);
        IF n <> 1000
           OR EXISTS (SELECT * FROM sample.limited EXCEPT ALL SELECT * FROM sample.ref WHERE id <= 1000)
           OR EXISTS (SELECT * FROM sample.ref WHERE id <= 1000 EXCEPT ALL SELECT * FROM sample.limited) THEN
            RAISE EXCEPTION 'sample: a load at RUN_COMPRESSION_LEVEL=% has other rows than COPY''s first 1000 (%)',
                level, n;
        END IF;
        FOR i IN SELECT indexrelid::regclass FROM pg_index WHERE indrelid = 'sample.limited'::regclass LOOP
            PERFORM bt_index_parent_check(i, heapallindexed => true, rootdescend => true);
        END LOOP;
        RAISE NOTICE 'sample: a load at RUN_COMPRESSION_LEVEL=%: % rows, its indexes checked', level, n;
    END LOOP;
    BEGIN
        PERFORM sample.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst', 'OUTPUT=sample.limited',
                                  'TYPE=CSV', 'LIMIT=10', 'RUN_COMPRESSION_LEVEL=2147483648']);
        RAISE EXCEPTION 'sample: RUN_COMPRESSION_LEVEL=2147483648 was taken';
    EXCEPTION WHEN invalid_parameter_value THEN
        RAISE NOTICE 'sample: RUN_COMPRESSION_LEVEL=2147483648 refused: %', SQLERRM;
    END;
END $$;
