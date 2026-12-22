\set ON_ERROR_STOP on
-- Run after setup.sql to reproduce the old BUFFERED writer's duplicate-key case.
DROP INDEX writer_probe.writer_probe_target_bucket;
CREATE INDEX writer_probe_target_bucket ON writer_probe.target (bucket);
