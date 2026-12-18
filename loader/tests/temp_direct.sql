\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE SCHEMA IF NOT EXISTS temp_direct_test;
CREATE OR REPLACE FUNCTION temp_direct_test.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;

CREATE TEMP TABLE input_rows (id bigint, observed_at timestamp, label text, bucket integer);
COPY input_rows FROM '/bench-data/sample-input.data' WITH (FORMAT csv);
CREATE TEMP TABLE expected AS SELECT * FROM input_rows LIMIT 1000;
CREATE TEMP TABLE one_worker (LIKE input_rows);
CREATE TEMP TABLE two_workers (LIKE input_rows);
CREATE INDEX two_workers_id ON two_workers (id);
SELECT count FROM temp_direct_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=pg_temp.one_worker', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=1']);
DO $$ BEGIN
    IF EXISTS (SELECT * FROM expected EXCEPT ALL SELECT * FROM one_worker)
       OR EXISTS (SELECT * FROM one_worker EXCEPT ALL SELECT * FROM expected) THEN
        RAISE EXCEPTION 'one-worker temporary table differs from the input';
    END IF;
END $$;
SELECT count FROM temp_direct_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=pg_temp.two_workers', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2']);
DO $$ BEGIN
    IF EXISTS (SELECT * FROM expected EXCEPT ALL SELECT * FROM two_workers)
       OR EXISTS (SELECT * FROM two_workers EXCEPT ALL SELECT * FROM expected) THEN
        RAISE EXCEPTION 'two-worker temporary table differs from the input';
    END IF;
END $$;
SELECT bt_index_check('pg_temp.two_workers_id'::regclass, true);
CREATE TEMP TABLE toasted (id bigint, payload text);
ALTER TABLE toasted ALTER COLUMN payload SET STORAGE EXTERNAL;
CREATE INDEX toasted_id ON toasted (id);
SELECT count FROM temp_direct_test.load(ARRAY['INPUT=/bench-data/temp-toast.csv.seek.zst',
    'OUTPUT=pg_temp.toasted', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
SELECT count FROM temp_direct_test.load(ARRAY['INPUT=/bench-data/temp-toast.csv.seek.zst',
    'OUTPUT=pg_temp.toasted', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
DO $$ DECLARE toast_oid oid; toast_rows bigint; idx regclass; BEGIN
    IF (SELECT count(*) FROM toasted) <> 2000
       OR (SELECT count(DISTINCT id) FROM toasted) <> 1000
       OR (SELECT count(*) FROM toasted WHERE id BETWEEN 1 AND 1000 AND payload = repeat(md5(id::text), 300)) <> 2000 THEN
        RAISE EXCEPTION 'temporary TOAST data differs from the input';
    END IF;
    SELECT reltoastrelid INTO toast_oid FROM pg_class WHERE oid = 'pg_temp.toasted'::regclass;
    EXECUTE format('SELECT count(*) FROM %s', toast_oid::regclass) INTO toast_rows;
    IF toast_rows = 0 OR EXISTS (SELECT FROM verify_heapam(toast_oid::regclass)) THEN
        RAISE EXCEPTION 'temporary TOAST verification failed';
    END IF;
    FOR idx IN SELECT indexrelid FROM pg_index WHERE indrelid = toast_oid LOOP
        PERFORM bt_index_check(idx, true);
    END LOOP;
END $$;
SELECT bt_index_check('pg_temp.toasted_id'::regclass, true);
SELECT count FROM temp_direct_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=pg_temp.two_workers', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2']);
DO $$ BEGIN
    IF EXISTS ((SELECT * FROM expected UNION ALL SELECT * FROM expected) EXCEPT ALL SELECT * FROM two_workers)
       OR EXISTS (SELECT * FROM two_workers EXCEPT ALL (SELECT * FROM expected UNION ALL SELECT * FROM expected)) THEN
        RAISE EXCEPTION 'temporary table append differs from the input';
    END IF;
END $$;
SELECT bt_index_check('pg_temp.two_workers_id'::regclass, true);
