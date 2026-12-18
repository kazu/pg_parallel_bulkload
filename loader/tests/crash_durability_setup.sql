\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE SCHEMA durability_probe;
CREATE TABLE durability_probe.base (id bigint PRIMARY KEY, payload text);
CREATE TABLE durability_probe.upstream (LIKE durability_probe.base INCLUDING ALL);
-- loaded with more pages than the WAL since the checkpoint below, so that
-- the load reads that WAL for truncations: one truncated after it, one not
CREATE TABLE durability_probe.large (LIKE durability_probe.base INCLUDING ALL);
CREATE TABLE durability_probe.untouched (LIKE durability_probe.base INCLUDING ALL);
ALTER TABLE durability_probe.base ALTER COLUMN payload SET STORAGE EXTERNAL;
ALTER TABLE durability_probe.upstream ALTER COLUMN payload SET STORAGE EXTERNAL;
ALTER TABLE durability_probe.large ALTER COLUMN payload SET STORAGE EXTERNAL;
ALTER TABLE durability_probe.untouched ALTER COLUMN payload SET STORAGE EXTERNAL;
INSERT INTO durability_probe.base VALUES (-1, repeat(md5('seed'), 300));
INSERT INTO durability_probe.upstream SELECT * FROM durability_probe.base;
INSERT INTO durability_probe.large SELECT * FROM durability_probe.base;
INSERT INTO durability_probe.untouched SELECT * FROM durability_probe.base;
CREATE FUNCTION durability_probe.load(IN options text[], OUT skip bigint, OUT count bigint,
 OUT parse_errors bigint, OUT duplicate_new bigint, OUT duplicate_old bigint,
 OUT system_time float8, OUT user_time float8, OUT duration float8)
AS '$libdir/ppbl', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
COPY (SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 1000) i)
 TO '/bench-data/durability.csv' WITH (FORMAT csv);
COPY (SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 10000) i)
 TO '/bench-data/durability_large.csv' WITH (FORMAT csv);
CHECKPOINT;
