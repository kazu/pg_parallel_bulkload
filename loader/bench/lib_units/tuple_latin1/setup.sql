\set ON_ERROR_STOP on
\connect postgres
DROP DATABASE IF EXISTS tuple_probe_latin1 WITH (FORCE);
CREATE DATABASE tuple_probe_latin1 WITH TEMPLATE template0 ENCODING 'LATIN1' LC_COLLATE 'C' LC_CTYPE 'C';
\connect tuple_probe_latin1
CREATE OR REPLACE FUNCTION probe_tuple_to_cstring(regclass, integer)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_tuple_to_cstring' LANGUAGE C STRICT;
CREATE TABLE source_row (value text);
INSERT INTO source_row VALUES (convert_from(decode('e9', 'hex'), 'LATIN1'));
