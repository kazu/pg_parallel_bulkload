CREATE TABLE IF NOT EXISTS ppbl_probe_record_text (value text);
CREATE TABLE IF NOT EXISTS ppbl_probe_record_int (value integer);
CREATE TABLE IF NOT EXISTS ppbl_probe_record_bigint (value bigint);
CREATE TABLE IF NOT EXISTS ppbl_probe_record_float (value real);
CREATE TABLE IF NOT EXISTS ppbl_probe_record_numeric (value numeric);
CREATE OR REPLACE FUNCTION ppbl_probe_binary_record(integer, text, text, integer)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_binary_record'
LANGUAGE C STRICT;
