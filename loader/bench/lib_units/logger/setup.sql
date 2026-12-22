CREATE OR REPLACE FUNCTION ppbl_probe_logger(text, boolean, boolean, integer, text, integer)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_logger'
LANGUAGE C STRICT;

CREATE OR REPLACE FUNCTION ppbl_probe_logger_concurrent(text, text, integer)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_logger_concurrent'
LANGUAGE C STRICT;

CREATE OR REPLACE FUNCTION ppbl_probe_lsf_directory(text, boolean)
RETURNS TABLE(output_hex text, seconds double precision,
              cpu_seconds double precision, status text)
AS '$libdir/ppbl', 'ppbl_probe_lsf_directory'
LANGUAGE C STRICT;
