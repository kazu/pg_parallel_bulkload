\set ON_ERROR_STOP on
-- Loads with two workers into tables created in the loading transaction: the
-- workers see the leader's uncommitted catalog rows, including rows the
-- transaction created and then changed (ALTER TABLE).
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE SCHEMA IF NOT EXISTS fresh_table_test;
CREATE OR REPLACE FUNCTION fresh_table_test.load(IN options text[], OUT skip bigint, OUT count bigint,
    OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;

CREATE TEMP TABLE input_rows (id bigint, observed_at timestamp, label text, bucket integer);
COPY input_rows FROM '/bench-data/sample-input.data' WITH (FORMAT csv);
CREATE TEMP TABLE expected AS SELECT * FROM input_rows LIMIT 1000;
CREATE TEMP TABLE expected_toast AS
SELECT i::bigint AS id, repeat(md5(i::text), 300) AS payload FROM generate_series(1, 1000) i;

DROP TABLE IF EXISTS fresh_table_test.created, fresh_table_test.altered, fresh_table_test.toasted,
    fresh_table_test.merged;
BEGIN;
CREATE TABLE fresh_table_test.created (id bigint, observed_at timestamp, label text, bucket integer);
CREATE INDEX created_id ON fresh_table_test.created (id);
SELECT count FROM fresh_table_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=fresh_table_test.created', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2']);
CREATE TABLE fresh_table_test.altered (id bigint, observed_at timestamp, label text);
ALTER TABLE fresh_table_test.altered ADD COLUMN bucket integer;
SELECT count FROM fresh_table_test.load(ARRAY['INPUT=/bench-data/sample-input.seek.zst',
    'OUTPUT=fresh_table_test.altered', 'TYPE=CSV', 'LIMIT=1000', 'PARALLEL_WORKERS=2']);
CREATE TABLE fresh_table_test.toasted (id bigint PRIMARY KEY, payload text);
ALTER TABLE fresh_table_test.toasted ALTER COLUMN payload SET STORAGE EXTERNAL;
SELECT count FROM fresh_table_test.load(ARRAY['INPUT=/bench-data/temp-toast.csv.seek.zst',
    'OUTPUT=fresh_table_test.toasted', 'TYPE=CSV', 'PARALLEL_WORKERS=2']);
-- processes that only merge open the indexes after the leader gave them new files
CREATE TABLE fresh_table_test.merged (id bigint PRIMARY KEY, payload text);
ALTER TABLE fresh_table_test.merged ALTER COLUMN payload SET STORAGE EXTERNAL;
SELECT count FROM fresh_table_test.load(ARRAY['INPUT=/bench-data/temp-toast.csv.seek.zst',
    'OUTPUT=fresh_table_test.merged', 'TYPE=CSV', 'PARALLEL_WORKERS=2', 'MERGE_WORKERS=4']);
COMMIT;
DO $$ BEGIN
    IF EXISTS (SELECT * FROM expected EXCEPT ALL SELECT * FROM fresh_table_test.created)
       OR EXISTS (SELECT * FROM fresh_table_test.created EXCEPT ALL SELECT * FROM expected) THEN
        RAISE EXCEPTION 'table created in the loading transaction differs from the input';
    END IF;
    IF EXISTS (SELECT * FROM expected EXCEPT ALL SELECT * FROM fresh_table_test.altered)
       OR EXISTS (SELECT * FROM fresh_table_test.altered EXCEPT ALL SELECT * FROM expected) THEN
        RAISE EXCEPTION 'table created and altered in the loading transaction differs from the input';
    END IF;
    IF EXISTS (SELECT * FROM expected_toast EXCEPT ALL SELECT * FROM fresh_table_test.toasted)
       OR EXISTS (SELECT * FROM fresh_table_test.toasted EXCEPT ALL SELECT * FROM expected_toast) THEN
        RAISE EXCEPTION 'TOAST table created in the loading transaction differs from the input';
    END IF;
    IF EXISTS (SELECT * FROM expected_toast EXCEPT ALL SELECT * FROM fresh_table_test.merged)
       OR EXISTS (SELECT * FROM fresh_table_test.merged EXCEPT ALL SELECT * FROM expected_toast) THEN
        RAISE EXCEPTION 'table loaded with merge-only processes differs from the input';
    END IF;
END $$;
SELECT bt_index_check('fresh_table_test.created_id'::regclass, true);
SELECT bt_index_check('fresh_table_test.toasted_pkey'::regclass, true);
SELECT bt_index_check((reltoastrelid::regclass::text || '_index')::regclass, true)
FROM pg_class WHERE oid = 'fresh_table_test.toasted'::regclass;
SELECT bt_index_check('fresh_table_test.merged_pkey'::regclass, true);
SELECT bt_index_check((reltoastrelid::regclass::text || '_index')::regclass, true)
FROM pg_class WHERE oid = 'fresh_table_test.merged'::regclass;
DROP TABLE fresh_table_test.created, fresh_table_test.altered, fresh_table_test.toasted,
    fresh_table_test.merged;
