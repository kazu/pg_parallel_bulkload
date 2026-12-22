\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS ppbl CASCADE;
\! /usr/bin/mkdir -p /tmp/ppbl-unit-special
\! /usr/bin/rm -f /tmp/ppbl-unit-special/input.csv /tmp/ppbl-unit-special/output.bin /tmp/ppbl-unit-special/output.bin.ctl /tmp/ppbl-unit-special/output.bin.seek.zst /tmp/ppbl-unit-special/function.bin /tmp/ppbl-unit-special/function.bin.ctl /tmp/ppbl-unit-special/function.bin.seek.zst
DROP SCHEMA IF EXISTS special_probe CASCADE;
CREATE SCHEMA special_probe;
CREATE TABLE special_probe.target (id integer, label text);
CREATE TABLE special_probe.target_args (id integer, label text);
CREATE TABLE special_probe.target_default (id integer, label text);
CREATE TABLE special_probe.target_variadic (id integer, label text);
CREATE TABLE special_probe.target_null (id integer, label text);
CREATE TABLE special_probe.target_direct (id integer, label text);
CREATE INDEX target_direct_id_idx ON special_probe.target_direct (id);
CREATE TABLE special_probe.target_toast (id integer, label text);
CREATE INDEX target_toast_id_idx ON special_probe.target_toast (id);
CREATE TABLE special_probe.target_empty (id integer, label text);
CREATE INDEX target_empty_id_idx ON special_probe.target_empty (id);
CREATE TABLE special_probe.target_error (id integer, label text);
CREATE TABLE special_probe.error_result (sqlstate text, message text);
CREATE TABLE special_probe.target_binary_reload (id integer, label text);
CREATE TABLE special_probe.target_function_reload (id integer, label text);
CREATE FUNCTION special_probe.rows() RETURNS SETOF special_probe.target
LANGUAGE SQL AS $$
    SELECT id, 'item-' || id::text
    FROM generate_series(1, 100000) AS id
$$;
CREATE FUNCTION special_probe.rows_args(label text, first_id integer)
RETURNS SETOF special_probe.target_args LANGUAGE SQL AS $$
    SELECT id, label || id::text
    FROM generate_series(first_id, first_id + 2) AS id
$$;
CREATE FUNCTION special_probe.rows_default(first_id integer DEFAULT 501)
RETURNS SETOF special_probe.target_default LANGUAGE SQL AS $$
    SELECT id, 'default-' || id::text
    FROM generate_series(first_id, first_id + 1) AS id
$$;
CREATE FUNCTION special_probe.rows_variadic(VARIADIC ids integer[])
RETURNS SETOF special_probe.target_variadic LANGUAGE SQL AS $$
    SELECT id, 'variadic-' || id::text FROM unnest(ids) AS id
$$;
CREATE FUNCTION special_probe.rows_null(prefix text)
RETURNS SETOF special_probe.target_null LANGUAGE SQL AS $$
    SELECT 801, coalesce(prefix, 'null')
$$;
CREATE FUNCTION special_probe.rows_direct() RETURNS SETOF special_probe.target_direct
LANGUAGE SQL AS $$
    SELECT id, 'direct-' || id::text FROM generate_series(1, 100000) AS id
$$;
CREATE FUNCTION special_probe.rows_toast() RETURNS SETOF special_probe.target_toast
LANGUAGE SQL AS $$
    SELECT 1, string_agg(md5(i::text), '' ORDER BY i)
    FROM generate_series(1, 512) AS i
$$;
CREATE FUNCTION special_probe.rows_empty() RETURNS SETOF special_probe.target_empty
LANGUAGE SQL AS $$ SELECT 1, 'empty'::text WHERE false $$;
CREATE FUNCTION special_probe.rows_error() RETURNS SETOF special_probe.target_error
LANGUAGE SQL AS $$
    SELECT 1 / (id - id), 'error'::text FROM generate_series(1, 1) AS g(id)
$$;
COPY (
    SELECT id, 'item-' || id::text
    FROM generate_series(1, 100000) AS id
) TO '/tmp/ppbl-unit-special/input.csv' WITH CSV;
