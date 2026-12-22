CREATE OR REPLACE FUNCTION ppbl_probe_binary_col(text, boolean, integer)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_binary_col'
LANGUAGE C STRICT;
