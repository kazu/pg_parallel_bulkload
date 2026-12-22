CREATE OR REPLACE FUNCTION ppbl_probe_reader_settings(text, text, integer)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_reader_settings'
LANGUAGE C STRICT;
