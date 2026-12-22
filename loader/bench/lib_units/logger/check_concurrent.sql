\set ON_ERROR_STOP on
-- Supply path, prefix_a, prefix_b, and iterations with psql -v.
SELECT right(pg_read_file(:'path'), 1) = E'\n' AS newline_ok \gset
\if :newline_ok
\else
\echo concurrent LOGFILE has no final newline
SELECT 1 / 0;
\endif

CREATE TEMP TABLE logger_actual AS
SELECT line
FROM regexp_split_to_table(
    (SELECT left(contents, length(contents) - 1)
     FROM (SELECT pg_read_file(:'path') AS contents) file),
    E'\n'
) AS line;

CREATE TEMP TABLE logger_expected AS
SELECT :'prefix_a' || lpad(n::text, 6, '0') AS line
FROM generate_series(0, :iterations::integer - 1) AS n
UNION ALL
SELECT :'prefix_b' || lpad(n::text, 6, '0') AS line
FROM generate_series(0, :iterations::integer - 1) AS n;

DO $$
BEGIN
    IF EXISTS (SELECT line FROM logger_actual EXCEPT ALL SELECT line FROM logger_expected)
       OR EXISTS (SELECT line FROM logger_expected EXCEPT ALL SELECT line FROM logger_actual) THEN
        RAISE EXCEPTION 'concurrent LOGFILE has missing, extra, duplicate, or mixed lines';
    END IF;
END;
$$;
