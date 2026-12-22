COPY (
WITH cases(fixture, relid, field, encoding, repetitions) AS (
    VALUES
        ('int4_ok', 'lib_units_convert.int4_target'::regclass, '42', -1, 2000000),
        ('int4_bad', 'lib_units_convert.int4_target'::regclass, 'not-an-int', -1, 1),
        ('numeric_typmod', 'lib_units_convert.numeric_target'::regclass, '12.3', -1, 1000000),
        ('text_empty', 'lib_units_convert.text_target'::regclass, '', -1, 1000000),
        ('varchar_limit', 'lib_units_convert.varchar_target'::regclass, 'abcd', -1, 1000000),
        ('varchar_overflow', 'lib_units_convert.varchar_target'::regclass, 'abcde', -1, 1),
        ('date_ok', 'lib_units_convert.date_target'::regclass, '2026-01-02', -1, 1000000),
        ('utf8_validate', 'lib_units_convert.text_target'::regclass, '日本語', pg_char_to_encoding('UTF8'), 1000000)
)
SELECT c.fixture, 'former_value', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM cases AS c
CROSS JOIN LATERAL lib_units_convert.probe_former_value(c.relid, c.field, c.encoding, c.repetitions) AS p
ORDER BY c.fixture
) TO STDOUT WITH CSV;

COPY (
WITH cases(fixture, target_oid, source_oid) AS (
    VALUES
        ('desc_equal', 'lib_units_convert.int4_target'::regclass,
         'lib_units_convert.notnull_target'::regclass),
        ('desc_different', 'lib_units_convert.int4_target'::regclass,
         'lib_units_convert.text_target'::regclass),
        ('desc_natts_error', 'lib_units_convert.int4_target'::regclass,
         'lib_units_convert.two_target'::regclass)
)
SELECT c.fixture, 'tupledesc_match', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM cases AS c
CROSS JOIN LATERAL lib_units_convert.probe_tupledesc_match(c.target_oid, c.source_oid) AS p
ORDER BY c.fixture
) TO STDOUT WITH CSV;

COPY (
WITH cases(fixture, filter_name, value, repetitions) AS (
    VALUES
        ('filter_sql', 'lib_units_convert.add_one(integer)', 1, 100000),
        ('filter_strict_null', 'lib_units_convert.strict_add_one(integer)', NULL::integer, 100000),
        ('filter_default', 'lib_units_convert.add_default(integer,integer)', 2, 100000),
        ('filter_null_result', 'lib_units_convert.return_null(integer)', 1, 1),
        ('filter_error', 'lib_units_convert.division(integer)', 0, 1)
)
SELECT c.fixture, 'filter_tuple', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM cases AS c
CROSS JOIN LATERAL lib_units_convert.probe_filter_tuple(
    'lib_units_convert.int4_target'::regclass, c.filter_name, c.value, c.repetitions) AS p
ORDER BY c.fixture
) TO STDOUT WITH CSV;

COPY (
WITH cases(fixture, relid, value, check_constraints, repetitions) AS (
    VALUES
        ('constraints_ok', 'lib_units_convert.check_target'::regclass, 1, true, 10000000),
        ('constraints_rejected', 'lib_units_convert.check_target'::regclass, -1, true, 1),
        ('constraints_disabled', 'lib_units_convert.check_target'::regclass, -1, false, 10000000),
        ('notnull_checked', 'lib_units_convert.notnull_target'::regclass, NULL::integer, true, 1),
        ('notnull_always', 'lib_units_convert.notnull_target'::regclass, NULL::integer, false, 1)
)
SELECT c.fixture, 'checker_constraints', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM cases AS c
CROSS JOIN LATERAL lib_units_convert.probe_constraints(
    c.relid, c.value, c.check_constraints, c.repetitions) AS p
ORDER BY c.fixture
) TO STDOUT WITH CSV;
