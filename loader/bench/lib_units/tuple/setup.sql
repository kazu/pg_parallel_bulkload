\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION probe_tuple_to_cstring(regclass, integer)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_tuple_to_cstring' LANGUAGE C STRICT;
CREATE SCHEMA IF NOT EXISTS tuple_probe;
DROP TABLE IF EXISTS tuple_probe.ordinary;
DROP TABLE IF EXISTS tuple_probe.empty_value;
DROP TABLE IF EXISTS tuple_probe.null_value;
DROP TABLE IF EXISTS tuple_probe.special;
DROP TABLE IF EXISTS tuple_probe.dropped;
CREATE TABLE tuple_probe.ordinary (id integer, label text);
CREATE TABLE tuple_probe.empty_value (label text);
CREATE TABLE tuple_probe.null_value (label text);
CREATE TABLE tuple_probe.special (label text);
CREATE TABLE tuple_probe.dropped (id integer, removed integer, label text);
INSERT INTO tuple_probe.ordinary VALUES (42, 'plain');
INSERT INTO tuple_probe.empty_value VALUES ('');
INSERT INTO tuple_probe.null_value VALUES (NULL);
INSERT INTO tuple_probe.special VALUES ($$a,"b\c (x)$$);
INSERT INTO tuple_probe.dropped VALUES (7, 99, 'z');
ALTER TABLE tuple_probe.dropped DROP COLUMN removed;
