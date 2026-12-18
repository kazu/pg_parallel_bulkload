\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE SCHEMA IF NOT EXISTS parity;
DROP TABLE IF EXISTS parity.actual, parity.before, parity.after CASCADE;
CREATE TABLE parity.actual (id bigint PRIMARY KEY, label text NOT NULL, bucket integer NOT NULL CHECK (bucket >= 0));
CREATE INDEX actual_label ON parity.actual (label);
INSERT INTO parity.actual VALUES (-1, 'seed', 1);
CREATE TABLE parity.before AS TABLE parity.actual;
CREATE TABLE parity.after AS SELECT * FROM parity.before UNION ALL
    SELECT n, 'label-' || n, n % 10 FROM generate_series(1, :rows) n;
COPY (SELECT n, 'label-' || n, n % 10 FROM generate_series(1, :rows) n)
    TO '/parity-data/crash-input.csv' WITH (FORMAT csv);
CREATE OR REPLACE FUNCTION parity.pause_first(bigint, text, integer)
RETURNS parity.actual LANGUAGE plpgsql VOLATILE AS $$
BEGIN
    IF $1 = 1 THEN
        WHILE (pg_stat_file('/parity-data/fault.go', true)).size IS NULL LOOP
            PERFORM pg_sleep(0.01);
        END LOOP;
    END IF;
    RETURN ROW($1, $2, $3)::parity.actual;
END
$$;
CHECKPOINT;
