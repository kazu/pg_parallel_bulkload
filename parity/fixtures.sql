\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE SCHEMA IF NOT EXISTS parity;
DROP TABLE IF EXISTS parity.reference, parity.actual, parity.input_rows CASCADE;
CREATE TABLE parity.reference (
    id bigint PRIMARY KEY,
    label text NOT NULL,
    bucket integer NOT NULL CHECK (bucket >= 0)
);
CREATE TABLE parity.actual (LIKE parity.reference INCLUDING ALL);
CREATE INDEX reference_label ON parity.reference (label);
CREATE INDEX actual_label ON parity.actual (label);
CREATE INDEX reference_partial ON parity.reference (bucket) WHERE bucket < 5;
CREATE INDEX actual_partial ON parity.actual (bucket) WHERE bucket < 5;
CREATE INDEX reference_expression ON parity.reference (lower(label));
CREATE INDEX actual_expression ON parity.actual (lower(label));
SELECT :'kind' = 'include' AS with_include \gset
\if :with_include
CREATE INDEX reference_include ON parity.reference (bucket) INCLUDE (label);
CREATE INDEX actual_include ON parity.actual (bucket) INCLUDE (label);
\endif
INSERT INTO parity.reference VALUES (-1, 'seed', 1);
INSERT INTO parity.actual TABLE parity.reference;
CREATE TABLE parity.input_rows AS
SELECT n AS id, CASE WHEN n % 10 = 0 THEN repeat(md5(n::text), 160) ELSE 'label-' || n END AS label, n % 10 AS bucket
FROM generate_series(1, 10000) n;
\! rm -f /parity-data/input.csv
COPY parity.input_rows TO '/parity-data/input.csv' WITH (FORMAT csv);
\! printf '1,duplicate,1\n10001,invalid,-1\n10002,,2\ninvalid,label,3\n' >> /parity-data/input.csv
