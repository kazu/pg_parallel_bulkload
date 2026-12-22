\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION ppbl_probe_function_parser(
    regclass, text, text, text, integer
) RETURNS TABLE(stage text, output_hex text, seconds float8,
                cpu_seconds float8, status text)
AS '$libdir/ppbl', 'ppbl_probe_function_parser' LANGUAGE C STRICT;
DROP SCHEMA IF EXISTS function_probe CASCADE;
CREATE SCHEMA function_probe;
CREATE TABLE function_probe.target (id integer, label text);
CREATE TABLE function_probe.target_args (id integer, label text);
CREATE TABLE function_probe.target_default (id integer, label text);
CREATE TABLE function_probe.target_variadic (id integer, label text);
CREATE TABLE function_probe.target_null (id integer, label text);
CREATE TABLE function_probe.target_direct (id integer, label text);
CREATE TABLE function_probe.target_record (id integer, label text);
CREATE FUNCTION function_probe.rows() RETURNS SETOF function_probe.target
LANGUAGE SQL AS $$
    SELECT id, 'item-' || id::text FROM generate_series(1, 20000) AS id
$$;
CREATE FUNCTION function_probe.rows_args(label text, first_id integer)
RETURNS SETOF function_probe.target_args LANGUAGE SQL AS $$
    SELECT id, label || id::text FROM generate_series(first_id, first_id + 2) AS id
$$;
CREATE FUNCTION function_probe.rows_default(first_id integer DEFAULT 501)
RETURNS SETOF function_probe.target_default LANGUAGE SQL AS $$
    SELECT id, 'default-' || id::text FROM generate_series(first_id, first_id + 1) AS id
$$;
CREATE FUNCTION function_probe.rows_variadic(VARIADIC ids integer[])
RETURNS SETOF function_probe.target_variadic LANGUAGE SQL AS $$
    SELECT id, 'variadic-' || id::text FROM unnest(ids) AS id
$$;
CREATE FUNCTION function_probe.rows_null(prefix text)
RETURNS SETOF function_probe.target_null LANGUAGE SQL AS $$
    SELECT 801, coalesce(prefix, 'null')
$$;
CREATE FUNCTION function_probe.rows_direct()
RETURNS SETOF function_probe.target_direct LANGUAGE SQL AS $$
    SELECT id, 'direct-' || id::text FROM generate_series(1, 20000) AS id
$$;
CREATE FUNCTION function_probe.rows_record()
RETURNS TABLE(id integer, label text) LANGUAGE SQL AS $$
    SELECT id, 'record-' || id::text FROM generate_series(901, 903) AS id
$$;
CREATE FUNCTION function_probe.rows_strict(prefix text)
RETURNS SETOF function_probe.target_null LANGUAGE SQL STRICT AS $$
    SELECT 802, prefix || '802'
$$;
