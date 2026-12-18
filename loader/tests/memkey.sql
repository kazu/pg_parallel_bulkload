-- Probe for the memcomparable keys (ring/src/memkey.rs, loader/src/keycmp.rs).
-- For every index whose key columns all have a memcomparable form: over pairs
-- of its leaf entries, the bytes order and test equal exactly as PostgreSQL's
-- comparators do (with the heap TID, by the keys alone, key equality and its
-- NULL), and its entries sorted by the bytes come back in the order ORDER BY
-- gives on the same columns, directions and NULL places, ties by ctid.  An
-- index with a column without one (a libc collation) keeps its comparators.
-- Then direct loads build the same indexes through the keys, onto an empty
-- table and onto one with entries, which amcheck accepts; the unique checks
-- keep PostgreSQL's NULL rules; and VERIFY_INDEX_ORDER's check raises on two
-- entries out of order.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
SET max_parallel_workers_per_gather = 0;
\! rm -f /bench-data/memkey-*.csv.seek.zst
DROP SCHEMA IF EXISTS memkey CASCADE;
CREATE SCHEMA memkey;
CREATE FUNCTION memkey.check(regclass)
RETURNS TABLE (index_name text, memcomparable bool, why text, entries bigint, pairs bigint,
               mismatches bigint)
AS '$libdir/ppbl', 'probe_memkey_check' LANGUAGE C STRICT;
CREATE FUNCTION memkey.sorted(regclass, text)
RETURNS TABLE (k bigint, blk bigint, off int)
AS '$libdir/ppbl', 'probe_memkey_sorted' LANGUAGE C STRICT;
CREATE FUNCTION memkey.check_order(regclass, text) RETURNS bool
AS '$libdir/ppbl', 'probe_memkey_check_order' LANGUAGE C STRICT;
CREATE FUNCTION memkey.load(regclass, text, filter text, workers int, extent_blocks int, slots int, slot_bytes int,
                            max_parse_errors bigint DEFAULT 0)
RETURNS TABLE (rows bigint, first_block bigint, end_block bigint, leader_filter_rows bigint, parse_errors bigint)
AS '$libdir/ppbl', 'probe_direct_load' LANGUAGE C;

CREATE TABLE memkey.sample (
    id int, i2 int2, i4 int4, i8 int8, f4 float4, f8 float8, b bool, d date, t time,
    ts timestamp, tz timestamptz, u uuid, by bytea, tc text COLLATE "C", vc varchar(40) COLLATE "C",
    n numeric, tl text);
-- the boundaries, one per row: the k-th of each type's list
INSERT INTO memkey.sample
SELECT k,
       ('{-32768,-1,0,1,32767}'::int2[])[k],
       ('{-2147483648,-1,0,1,2147483647}'::int4[])[k],
       ('{-9223372036854775808,-1,0,1,9223372036854775807}'::int8[])[k],
       ('{-Infinity,-3.4028235e38,-1.17549435e-38,-0,0,1.4e-45,1.17549435e-38,3.4028235e38,Infinity,NaN}'::float4[])[k],
       ('{-Infinity,-1.7976931348623157e308,-2.2250738585072014e-308,-0,0,5e-324,2.2250738585072014e-308,1.7976931348623157e308,Infinity,NaN}'::float8[])[k],
       ('{f,t}'::bool[])[k],
       ('{-infinity,4713-01-01 BC,2000-01-01,5874897-12-31,infinity}'::date[])[k],
       ('{00:00,00:00:00.000001,12:00,23:59:59.999999,24:00}'::time[])[k],
       ('{-infinity,4713-01-01 00:00 BC,2000-01-01,294276-12-31 23:59:59.999999,infinity}'::timestamp[])[k],
       ('{-infinity,4713-01-01 00:00+00 BC,2000-01-01 00:00+00,294276-12-31 23:59:59.999999+00,infinity}'::timestamptz[])[k],
       ('{00000000-0000-0000-0000-000000000000,7fffffff-ffff-ffff-ffff-ffffffffffff,80000000-0000-0000-0000-000000000000,ffffffff-ffff-ffff-ffff-ffffffffffff}'::uuid[])[k],
       (ARRAY['\x'::bytea, '\x00', '\x0000', '\x0001', '\x01', '\x61', '\x6100', '\x610062', '\x6162', '\xff', '\xff00', '\xffff'])[k],
       (ARRAY['', ' ', 'a', 'a ', 'ab', 'b', 'é', 'z', '~'])[k],
       (ARRAY['', 'A', 'a', 'aa', 'ab', 'é', 'éa'])[k],
       (ARRAY['NaN', 'Infinity', '-Infinity', '0', '-0.0', '1', '1.0', '1.00', '-1', '0.0001', '-0.0001', '1e100',
              '-1e100', '1e-100', '9999', '10000', '10000.0001', '123456789.987654321', '-123456789.987654321']::numeric[])[k],
       (ARRAY['', 'a', 'B', 'b'])[k]
FROM generate_series(1, 19) k;
SELECT setseed(0.16);
-- NULL in a column of every 11th row, many equal values
INSERT INTO memkey.sample
SELECT i,
       CASE WHEN i % 11 = 1 THEN NULL ELSE floor(random() * 65535 - 32768)::int2 END,
       CASE WHEN i % 11 = 2 THEN NULL ELSE floor((random() - 0.5) * 4294967294)::int4 END,
       CASE WHEN i % 11 = 3 THEN NULL ELSE (i % 50 - 25) * 368934881474191032 END,
       CASE WHEN i % 11 = 4 THEN NULL WHEN i % 13 = 0 THEN 'NaN' WHEN i % 13 = 1 THEN '-0'
            ELSE ((random() - 0.5) * 1e6)::float4 END,
       CASE WHEN i % 11 = 5 THEN NULL WHEN i % 13 = 2 THEN 'NaN' WHEN i % 13 = 3 THEN '-0'
            ELSE (random() - 0.5) * 1e300 END,
       CASE WHEN i % 11 = 6 THEN NULL ELSE random() < 0.5 END,
       CASE WHEN i % 11 = 7 THEN NULL ELSE date '2000-01-01' + floor((random() - 0.5) * 2e6)::int END,
       CASE WHEN i % 11 = 8 THEN NULL ELSE time '00:00' + random() * interval '24 hours' END,
       CASE WHEN i % 11 = 9 THEN NULL ELSE timestamp '2026-01-01' + (random() - 0.5) * interval '200 years' END,
       CASE WHEN i % 11 = 10 THEN NULL ELSE timestamptz '2026-01-01 00:00+00' + (i % 300) * interval '1 hour' END,
       CASE WHEN i % 11 = 0 THEN NULL ELSE md5((i % 900)::text)::uuid END,
       CASE WHEN i % 7 = 1 THEN NULL WHEN i % 89 = 0 THEN decode(repeat(md5((i % 80)::text), 60), 'hex')
            WHEN i % 5 = 0 THEN '\x00'::bytea || decode(substr(md5((i % 80)::text), 1, (i % 4) * 2), 'hex')
            ELSE decode(substr(md5((i % 300)::text), 1, (i % 6) * 2), 'hex') END,
       -- every 97th long enough for the index tuple to hold it compressed, and
       -- for the TOAST table to hold it of STORAGE EXTERNAL (memkey.external)
       CASE WHEN i % 7 = 2 THEN NULL WHEN i % 97 = 0 THEN repeat(md5((i % 400)::text), 75)
            ELSE substr(md5((i % 400)::text), 1, i % 7) END,
       CASE WHEN i % 7 = 3 THEN NULL ELSE upper(substr(md5((i % 200)::text), 1, i % 5)) || 'é' END,
       CASE WHEN i % 7 = 4 THEN NULL WHEN i % 17 = 0 THEN 'NaN' WHEN i % 17 = 1 THEN 'Infinity' WHEN i % 17 = 2 THEN '-Infinity'
            ELSE round(((random() - 0.5) * 2e6)::numeric, i % 5) * CASE WHEN i % 3 = 0 THEN 1e-8 ELSE 1 END END,
       md5(i::text)
FROM generate_series(20, 4019) i;

CREATE UNIQUE INDEX sample_id ON memkey.sample (id) WITH (deduplicate_items = off);
CREATE INDEX sample_i2 ON memkey.sample (i2) WITH (deduplicate_items = off);
CREATE INDEX sample_i4 ON memkey.sample (i4 DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_i8 ON memkey.sample (i8 NULLS FIRST) WITH (deduplicate_items = off);
CREATE INDEX sample_f4 ON memkey.sample (f4 DESC NULLS LAST) WITH (deduplicate_items = off);
CREATE INDEX sample_f8 ON memkey.sample (f8) WITH (deduplicate_items = off);
CREATE INDEX sample_b ON memkey.sample (b DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_d ON memkey.sample (d NULLS FIRST) WITH (deduplicate_items = off);
CREATE INDEX sample_t ON memkey.sample (t DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_ts ON memkey.sample (ts) WITH (deduplicate_items = off);
CREATE INDEX sample_tz ON memkey.sample (tz DESC NULLS LAST) WITH (deduplicate_items = off);
CREATE INDEX sample_u ON memkey.sample (u) WITH (deduplicate_items = off);
CREATE INDEX sample_by ON memkey.sample (by DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_by_asc ON memkey.sample (by NULLS FIRST) WITH (deduplicate_items = off);
CREATE INDEX sample_tc ON memkey.sample (tc) WITH (deduplicate_items = off);
CREATE INDEX sample_vc ON memkey.sample (vc DESC NULLS LAST) WITH (deduplicate_items = off);
CREATE INDEX sample_n ON memkey.sample (n) WITH (deduplicate_items = off);
CREATE INDEX sample_n_desc ON memkey.sample (n DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_tc_i4 ON memkey.sample (tc, i4 DESC) WITH (deduplicate_items = off);
CREATE INDEX sample_n_by_b ON memkey.sample (n DESC NULLS LAST, by NULLS FIRST, b) WITH (deduplicate_items = off);
CREATE INDEX sample_i8_u_tz ON memkey.sample (i8 NULLS FIRST, u DESC, tz) WITH (deduplicate_items = off);
CREATE INDEX sample_vc_f8_d ON memkey.sample (vc DESC, f8, d) WITH (deduplicate_items = off);
CREATE INDEX sample_lower ON memkey.sample (lower(tc)) WITH (deduplicate_items = off);
-- the default collation (libc): no memcomparable form, compared as before
CREATE INDEX sample_tl ON memkey.sample (tl) WITH (deduplicate_items = off);
CREATE INDEX sample_i4_tl ON memkey.sample (i4, tl) WITH (deduplicate_items = off);
CHECKPOINT;

\pset footer off
SELECT * FROM memkey.check('memkey.sample') ORDER BY index_name;
DO $$
BEGIN
    IF EXISTS (SELECT FROM memkey.check('memkey.sample')
               WHERE memcomparable AND (mismatches <> 0 OR pairs < 200000 OR entries < 4000)) THEN
        RAISE EXCEPTION 'memkey: bytes disagree with the comparators';
    END IF;
    IF (SELECT array_agg(index_name ORDER BY index_name) FROM memkey.check('memkey.sample') WHERE NOT memcomparable)
       IS DISTINCT FROM '{sample_i4_tl,sample_tl}' THEN
        RAISE EXCEPTION 'memkey: other indexes than the libc text ones keep their comparators';
    END IF;
END $$;

-- the order of the bytes is ORDER BY's, ties by ctid
CREATE FUNCTION memkey.order_by_agrees(regclass, text, text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    bad bigint;
BEGIN
    EXECUTE format(
        'SELECT count(*) FROM memkey.sorted(%L, %L) s
         FULL JOIN (SELECT row_number() OVER (ORDER BY %s, ctid) - 1 AS k, ctid FROM %s) o
           ON o.k = s.k AND o.ctid = format(''(%%s,%%s)'', s.blk, s.off)::tid
         WHERE o.k IS NULL OR s.k IS NULL', $1, $2, $3, $1) INTO bad;
    RETURN bad = 0;
END $$;
CREATE TABLE memkey.orders (index_name text, order_by text);
INSERT INTO memkey.orders VALUES
    ('sample_id', 'id'), ('sample_i2', 'i2'), ('sample_i4', 'i4 DESC'), ('sample_i8', 'i8 NULLS FIRST'),
    ('sample_f4', 'f4 DESC NULLS LAST'), ('sample_f8', 'f8'), ('sample_b', 'b DESC'),
    ('sample_d', 'd NULLS FIRST'), ('sample_t', 't DESC'), ('sample_ts', 'ts'),
    ('sample_tz', 'tz DESC NULLS LAST'), ('sample_u', 'u'), ('sample_by', 'by DESC'),
    ('sample_by_asc', 'by NULLS FIRST'), ('sample_tc', 'tc'), ('sample_vc', 'vc DESC NULLS LAST'),
    ('sample_n', 'n'), ('sample_n_desc', 'n DESC'), ('sample_tc_i4', 'tc, i4 DESC'),
    ('sample_n_by_b', 'n DESC NULLS LAST, by NULLS FIRST, b'),
    ('sample_i8_u_tz', 'i8 NULLS FIRST, u DESC, tz'), ('sample_vc_f8_d', 'vc DESC, f8, d'),
    ('sample_lower', 'lower(tc)');
CREATE TABLE memkey.agreed AS
SELECT index_name, memkey.order_by_agrees('memkey.sample', index_name, order_by) AS order_by_agrees
FROM memkey.orders;
SELECT * FROM memkey.agreed ORDER BY index_name;
DO $$
BEGIN
    IF (SELECT count(*) FROM memkey.agreed WHERE order_by_agrees) <> 23
       OR (SELECT count(*) FROM memkey.check('memkey.sample') WHERE memcomparable) <> 23 THEN
        RAISE EXCEPTION 'memkey: the order of the bytes is not ORDER BY''s';
    END IF;
END $$;

-- VERIFY_INDEX_ORDER: two leaf entries the other way round raise
DO $$
BEGIN
    PERFORM memkey.check_order('memkey.sample', 'sample_n');
    RAISE EXCEPTION 'memkey: entries out of order passed the check';
EXCEPTION WHEN internal_error THEN
    IF SQLERRM NOT LIKE '%sample_n%VERIFY_INDEX_ORDER%' THEN
        RAISE;
    END IF;
END $$;

-- direct loads through the keys: onto an empty table, then onto its entries
CREATE TABLE memkey.loaded (LIKE memkey.sample INCLUDING INDEXES);
COPY (SELECT * FROM memkey.sample WHERE id % 2 = 0) TO '/bench-data/memkey-even.csv' WITH (FORMAT csv);
COPY (SELECT * FROM memkey.sample WHERE id % 2 = 1) TO '/bench-data/memkey-odd.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 65536 /bench-data/memkey-even.csv /bench-data/memkey-even.csv.seek.zst
\! seekzstdsep convert --frame-size 65536 /bench-data/memkey-odd.csv /bench-data/memkey-odd.csv.seek.zst
SELECT rows FROM memkey.load('memkey.loaded', '/bench-data/memkey-even.csv.seek.zst', NULL, 4, 16, 16, 1048576);
SELECT rows FROM memkey.load('memkey.loaded', '/bench-data/memkey-odd.csv.seek.zst', NULL, 3, 16, 16, 1048576);
SELECT count(*) AS differing_rows
FROM ((TABLE memkey.sample EXCEPT ALL TABLE memkey.loaded) UNION ALL (TABLE memkey.loaded EXCEPT ALL TABLE memkey.sample)) d;
SELECT count(*) AS indexes_checked
FROM pg_index i, LATERAL (SELECT bt_index_parent_check(i.indexrelid, heapallindexed => true, rootdescend => true)) c
WHERE i.indrelid = 'memkey.loaded'::regclass;
CHECKPOINT;
DO $$
BEGIN
    IF (SELECT count(*) FROM ((TABLE memkey.sample EXCEPT ALL TABLE memkey.loaded)
                              UNION ALL (TABLE memkey.loaded EXCEPT ALL TABLE memkey.sample)) d) <> 0 THEN
        RAISE EXCEPTION 'memkey: the loaded rows differ';
    END IF;
    IF EXISTS (SELECT FROM memkey.check('memkey.loaded')
               WHERE memcomparable AND (mismatches <> 0 OR entries <> 4019)) THEN
        RAISE EXCEPTION 'memkey: the loaded indexes disagree with the comparators';
    END IF;
END $$;

-- direct loads of values the TOAST table holds: tc of STORAGE EXTERNAL (its
-- indexes' too), whose every 97th value goes there raw and is indexed raw
CREATE TABLE memkey.external (LIKE memkey.sample INCLUDING INDEXES);
ALTER TABLE memkey.external ALTER COLUMN tc SET STORAGE EXTERNAL;
SELECT rows FROM memkey.load('memkey.external', '/bench-data/memkey-even.csv.seek.zst', NULL, 4, 16, 16, 1048576);
SELECT rows FROM memkey.load('memkey.external', '/bench-data/memkey-odd.csv.seek.zst', NULL, 3, 16, 16, 1048576);
SELECT count(*) AS external_values FROM memkey.external WHERE pg_column_toast_chunk_id(tc) IS NOT NULL;
SELECT count(*) AS external_indexes_checked
FROM pg_index i, LATERAL (SELECT bt_index_parent_check(i.indexrelid, heapallindexed => true, rootdescend => true)) c
WHERE i.indrelid = 'memkey.external'::regclass;
CHECKPOINT;
DO $$
BEGIN
    IF (SELECT count(*) FROM ((TABLE memkey.sample EXCEPT ALL TABLE memkey.external)
                              UNION ALL (TABLE memkey.external EXCEPT ALL TABLE memkey.sample)) d) <> 0 THEN
        RAISE EXCEPTION 'memkey: the rows loaded with external values differ';
    END IF;
    IF (SELECT count(*) FROM memkey.external WHERE pg_column_toast_chunk_id(tc) IS NOT NULL)
       <> (SELECT count(*) FROM memkey.sample WHERE length(tc) = 2400) THEN
        RAISE EXCEPTION 'memkey: the long values did not go to the TOAST table';
    END IF;
    IF EXISTS (SELECT FROM memkey.check('memkey.external')
               WHERE memcomparable AND (mismatches <> 0 OR entries <> 4019)) THEN
        RAISE EXCEPTION 'memkey: the indexes of external values disagree with the comparators';
    END IF;
END $$;

-- unique: equal keys are an ERROR, NULLs are distinct unless NULLS NOT DISTINCT
CREATE TABLE memkey.uniq (a int8, b text COLLATE "C");
CREATE UNIQUE INDEX uniq_a_b ON memkey.uniq (a, b DESC);
CREATE TABLE memkey.uniq_nnd (a int8, b text COLLATE "C");
CREATE UNIQUE INDEX uniq_nnd_a_b ON memkey.uniq_nnd (a, b) NULLS NOT DISTINCT;
CREATE TABLE memkey.uniq_dup (a int8, b text COLLATE "C");
CREATE UNIQUE INDEX uniq_dup_a_b ON memkey.uniq_dup (a, b);
COPY (SELECT i % 3000, CASE WHEN i % 2 = 0 THEN NULL ELSE 'x' || (i / 3000) END FROM generate_series(0, 5999) i)
    TO '/bench-data/memkey-nulls.csv' WITH (FORMAT csv);
COPY (SELECT i, 'k' FROM generate_series(1, 5000) i UNION ALL SELECT 4321, 'k')
    TO '/bench-data/memkey-dup.csv' WITH (FORMAT csv);
\! seekzstdsep convert --frame-size 4096 /bench-data/memkey-nulls.csv /bench-data/memkey-nulls.csv.seek.zst
\! seekzstdsep convert --frame-size 4096 /bench-data/memkey-dup.csv /bench-data/memkey-dup.csv.seek.zst
SELECT rows AS distinct_nulls_loaded FROM memkey.load('memkey.uniq', '/bench-data/memkey-nulls.csv.seek.zst', NULL, 4, 16, 16, 1048576);
SELECT bt_index_parent_check('memkey.uniq_a_b', heapallindexed => true, rootdescend => true);
DO $$
BEGIN
    BEGIN
        PERFORM memkey.load('memkey.uniq_nnd', '/bench-data/memkey-nulls.csv.seek.zst', NULL, 4, 16, 16, 1048576);
        RAISE EXCEPTION 'memkey: equal NULLs passed NULLS NOT DISTINCT';
    EXCEPTION WHEN unique_violation THEN
    END;
    BEGIN
        PERFORM memkey.load('memkey.uniq_dup', '/bench-data/memkey-dup.csv.seek.zst', NULL, 4, 16, 16, 1048576);
        RAISE EXCEPTION 'memkey: a duplicate key passed the unique index';
    EXCEPTION WHEN unique_violation THEN
    END;
END $$;
SELECT 'memkey ok' AS result;
