\set ON_ERROR_STOP on
DROP FUNCTION IF EXISTS probe_legacy_binary_sink(text, integer);
CREATE OR REPLACE FUNCTION probe_legacy_binary_sink(output text, rows integer)
RETURNS TABLE(stage text, seconds float8, cpu_seconds float8,
              duplicate_new bigint, duplicate_old bigint)
AS '$libdir/ppbl', 'probe_legacy_binary_sink' LANGUAGE C VOLATILE STRICT;
\! /usr/bin/mkdir -p /tmp/ppbl-unit-binary
\! /usr/bin/rm -f /tmp/ppbl-unit-binary/output.bin /tmp/ppbl-unit-binary/output.bin.ctl
DROP SCHEMA IF EXISTS binary_probe CASCADE;
CREATE SCHEMA binary_probe;
