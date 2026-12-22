CREATE SCHEMA IF NOT EXISTS unit_csv;
DROP TABLE IF EXISTS unit_csv.fixture;
CREATE TABLE unit_csv.fixture (id integer, name text);

DO $$
DECLARE object_id oid;
BEGIN
    object_id := lo_from_bytea(0, convert_to(E'1,"a\nb"\r\n2,"NULL"\r\n3,NULL\r\n4,z\r\n', 'UTF8'));
    PERFORM lo_export(object_id, '/tmp/ppbl-unit-csv-multiline.csv');
    PERFORM lo_unlink(object_id);
    object_id := lo_from_bytea(0, convert_to(E'header,header\r\n1,a\r\n2,b\r\n', 'UTF8'));
    PERFORM lo_export(object_id, '/tmp/ppbl-unit-csv-skip.csv');
    PERFORM lo_unlink(object_id);
    object_id := lo_from_bytea(0, convert_to(E'1,a\r\nx,b\r\n2,c\r\n', 'UTF8'));
    PERFORM lo_export(object_id, '/tmp/ppbl-unit-csv-bad.csv');
    PERFORM lo_unlink(object_id);
END $$;

CREATE OR REPLACE FUNCTION ppbl_probe_csv_reader(integer, text, bigint, text, boolean,
                                                  bigint, integer, text)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_csv_reader'
LANGUAGE C STRICT;
