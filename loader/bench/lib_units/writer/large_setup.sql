\set ON_ERROR_STOP on
\ir setup.sql
TRUNCATE writer_probe.source, writer_probe.target, writer_probe.expected;
INSERT INTO writer_probe.source
SELECT n,
       TIMESTAMP '2020-01-01' + n * INTERVAL '1 second',
       'row-' || n::text,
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
