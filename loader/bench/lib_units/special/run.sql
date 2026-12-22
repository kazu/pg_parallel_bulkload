\set ON_ERROR_STOP on
CREATE TABLE special_probe.function_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows()', 'OUTPUT=special_probe.target',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_rows' AS fixture, 'function_load' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(
               concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_args_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_args(''arg-'', 201)',
    'OUTPUT=special_probe.target_args',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_args' AS fixture, 'function_load' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(
               concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_args)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_args_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_default_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_default()',
    'OUTPUT=special_probe.target_default',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_default' AS fixture, 'function_load' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_default)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_default_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_variadic_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_variadic(701, 702, 703)',
    'OUTPUT=special_probe.target_variadic',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_variadic' AS fixture, 'function_load' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_variadic)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_variadic_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_null_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_null(NULL)',
    'OUTPUT=special_probe.target_null',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_null' AS fixture, 'function_load' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_null)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_null_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_direct_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_direct()',
    'OUTPUT=special_probe.target_direct',
    'TYPE=FUNCTION', 'WRITER=DIRECT', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_direct' AS fixture, 'direct_writer' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_direct)),
               'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_direct_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_toast_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_toast()',
    'OUTPUT=special_probe.target_toast',
    'TYPE=FUNCTION', 'WRITER=DIRECT', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_toast' AS fixture, 'direct_writer' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT md5(label) FROM special_probe.target_toast)),
               'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_toast_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.function_empty_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_empty()',
    'OUTPUT=special_probe.target_empty',
    'TYPE=FUNCTION', 'WRITER=DIRECT', 'TRUNCATE=YES'
]);
COPY (
    SELECT 'function_empty' AS fixture, 'direct_writer' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old),
               'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_empty_result AS r
) TO STDOUT WITH CSV;

DO $$
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=special_probe.rows_error()',
            'OUTPUT=special_probe.target_error',
            'TYPE=FUNCTION', 'WRITER=DIRECT', 'TRUNCATE=YES'
        ]);
        RAISE EXCEPTION 'FUNCTION DIRECT error case unexpectedly succeeded';
    EXCEPTION WHEN division_by_zero THEN
        INSERT INTO special_probe.error_result VALUES (SQLSTATE, SQLERRM);
    END;
END $$;

CREATE TABLE special_probe.function_binary_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows_args(''bin-'', 901)',
    'OUTPUT=/tmp/ppbl-unit-special/function.bin',
    'TYPE=FUNCTION', 'WRITER=BINARY',
    'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)'
]);
COPY (
    SELECT 'function_binary' AS fixture, 'binary_writer' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                       r.duplicate_new, r.duplicate_old), 'UTF8'), 'hex') ||
           encode(pg_read_binary_file('/tmp/ppbl-unit-special/function.bin'), 'hex') ||
           encode(pg_read_binary_file('/tmp/ppbl-unit-special/function.bin.ctl'), 'hex')
               AS output_hex
    FROM special_probe.function_binary_result AS r
) TO STDOUT WITH CSV;

CREATE TABLE special_probe.binary_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-unit-special/input.csv',
    'OUTPUT=/tmp/ppbl-unit-special/output.bin',
    'TYPE=CSV', 'WRITER=BINARY',
    'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)'
]);
COPY (
    SELECT 'function_to_binary' AS fixture, 'binary_writer' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                       r.duplicate_new, r.duplicate_old), 'UTF8'), 'hex') ||
           encode(pg_read_binary_file('/tmp/ppbl-unit-special/output.bin'), 'hex') ||
           encode(pg_read_binary_file('/tmp/ppbl-unit-special/output.bin.ctl'), 'hex')
               AS output_hex
    FROM special_probe.binary_result AS r
) TO STDOUT WITH CSV;

-- ppbl.load's file reader requires seekable zstd; WRITER=BINARY writes raw records.
-- Keep conversion outside the timed ppbl.load call and preserve the raw file check.
\! seekzstdsep convert --finder fixed --finder-arg 20 /tmp/ppbl-unit-special/function.bin /tmp/ppbl-unit-special/function.bin.seek.zst

CREATE TABLE special_probe.function_reload_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-unit-special/function.bin.seek.zst',
    'OUTPUT=special_probe.target_function_reload',
    'TYPE=BINARY', 'WRITER=BUFFERED', 'TRUNCATE=YES',
    'COL=INTEGER', 'COL=CHAR(16)'
]);
COPY (
    SELECT 'function_binary_reload' AS fixture, 'binary_reader' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
                          FROM special_probe.target_function_reload)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.function_reload_result AS r
) TO STDOUT WITH CSV;

-- The CSV-to-BINARY output has the same fixed 20-byte record shape.
\! seekzstdsep convert --finder fixed --finder-arg 20 /tmp/ppbl-unit-special/output.bin /tmp/ppbl-unit-special/output.bin.seek.zst

CREATE TABLE special_probe.binary_reload_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-unit-special/output.bin.seek.zst',
    'OUTPUT=special_probe.target_binary_reload',
    'TYPE=BINARY', 'WRITER=BUFFERED', 'TRUNCATE=YES',
    'COL=INTEGER', 'COL=CHAR(16)'
]);
COPY (
    SELECT 'csv_binary_reload' AS fixture, 'binary_reader' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           r.duration AS seconds, r.system_time + r.user_time AS cpu_seconds,
           'ok' AS status,
           encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                         r.duplicate_new, r.duplicate_old,
                         (SELECT count(*) FROM special_probe.target_binary_reload),
                         (SELECT bool_and(label = 'item-' || id::text)
                          FROM special_probe.target_binary_reload)), 'UTF8'), 'hex') AS output_hex
    FROM special_probe.binary_reload_result AS r
) TO STDOUT WITH CSV;
