\set ON_ERROR_STOP on
\ir setup.sql
DELETE FROM writer_probe.source WHERE id > 40;
TRUNCATE writer_probe.expected;
INSERT INTO writer_probe.expected TABLE writer_probe.target;
INSERT INTO writer_probe.expected TABLE writer_probe.source;
