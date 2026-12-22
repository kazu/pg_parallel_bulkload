\set ON_ERROR_STOP on
CREATE TABLE function_probe.result AS
SELECT fixture.fixture, result.stage, result.output_hex,
       result.seconds, result.cpu_seconds, result.status
FROM (VALUES
    ('rows', 'function_probe.target'::regclass, 'function_probe.rows()', '', '', 128),
    ('args', 'function_probe.target_args'::regclass,
        'function_probe.rows_args(''arg-'', 201)', '', '', 128),
    ('default', 'function_probe.target_default'::regclass,
        'function_probe.rows_default()', '', '', 128),
    ('variadic', 'function_probe.target_variadic'::regclass,
        'function_probe.rows_variadic(701, 702, 703)', '', '', 128),
    ('null', 'function_probe.target_null'::regclass,
        'function_probe.rows_null(NULL)', '', '', 128),
    ('direct', 'function_probe.target_direct'::regclass,
        'function_probe.rows_direct()', '', '', 128),
    ('record', 'function_probe.target_record'::regclass,
        'function_probe.rows_record()', '', '', 128),
    ('stdin_error', 'function_probe.target'::regclass,
        'function_probe.rows()', 'STDIN', '', 1),
    ('encoding_error', 'function_probe.target'::regclass,
        'function_probe.rows()', '', 'UTF8', 1),
    ('strict_null_error', 'function_probe.target_null'::regclass,
        'function_probe.rows_strict(NULL)', '', '', 1)
) AS fixture(fixture, rel, function_name, input, encoding, cycles)
CROSS JOIN LATERAL ppbl_probe_function_parser(
    fixture.rel, fixture.function_name, fixture.input, fixture.encoding, fixture.cycles
) AS result;

COPY (
    SELECT fixture, stage, :'variant' AS variant, :rep::integer AS rep,
           seconds, cpu_seconds, status, output_hex
    FROM function_probe.result ORDER BY fixture, stage
) TO STDOUT WITH CSV;
