\set ON_ERROR_STOP on
\ir ../writer/setup.sql
TRUNCATE writer_probe.source, writer_probe.target, writer_probe.expected;
INSERT INTO writer_probe.source
SELECT n,
       TIMESTAMP '2020-01-01' + n * INTERVAL '1 second',
       'row-' || n::text || repeat('x', 300),
       n % 17
FROM generate_series(1, 40000) AS g(n);
INSERT INTO writer_probe.target
SELECT n,
       TIMESTAMP '2019-01-01' + n * INTERVAL '1 second',
       'existing-' || n::text,
       n % 17
FROM generate_series(100001, 100200) AS g(n);
INSERT INTO writer_probe.expected TABLE writer_probe.target;
INSERT INTO writer_probe.expected TABLE writer_probe.source;
DROP FUNCTION IF EXISTS probe_direct_writer(regclass, text);
CREATE FUNCTION probe_direct_writer(regclass, text)
RETURNS TABLE(stage text, seconds float8, cgroup_cpu_seconds float8,
              backend_cpu_seconds float8,
              num_dup_new bigint, num_dup_old bigint)
AS '$libdir/ppbl', 'probe_direct_writer' LANGUAGE C STRICT;
