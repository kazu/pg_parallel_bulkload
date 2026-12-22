CREATE SCHEMA IF NOT EXISTS unit_source;
DROP TABLE IF EXISTS unit_source.fixture;
CREATE TABLE unit_source.fixture (id integer, name text);
COPY (SELECT id, name FROM (VALUES (1, 'a'), (2, 'b')) AS data(id, name) ORDER BY id)
TO '/tmp/ppbl-unit-source.csv' WITH (FORMAT csv);

CREATE OR REPLACE FUNCTION ppbl_probe_file_source(integer, text, integer, integer, text)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_file_source'
LANGUAGE C STRICT;
