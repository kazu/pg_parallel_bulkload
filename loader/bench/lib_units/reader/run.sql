COPY (SELECT fixture, 'binary_col' AS stage, :'variant' AS variant,
       :rep::integer AS rep, result.seconds, result.cpu_seconds,
       result.status, encode(convert_to(result.output_hex, 'UTF8'), 'hex') AS output_hex
FROM (VALUES
    ('char', 'CHAR(4)', false),
    ('varchar_null', 'VARCHAR(8) NULLIF ''NULL''', false),
    ('offset', 'CHAR(3+4)', false),
    ('range', 'CHAR(3:6)', false),
    ('int2', 'SMALLINT', false),
    ('integer', 'INTEGER', false),
    ('int8', 'BIGINT', false),
    ('unsigned', 'UNSIGNED INTEGER', false),
    ('float', 'FLOAT', false),
    ('float8', 'DOUBLE', false),
    ('preserve_blanks', 'CHAR(4)', true)
) AS fixture(fixture, col, preserve_blanks)
CROSS JOIN LATERAL ppbl_probe_binary_col(
    fixture.col, fixture.preserve_blanks, 1000000
) AS result) TO STDOUT WITH CSV;
