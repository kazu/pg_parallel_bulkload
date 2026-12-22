\set ON_ERROR_STOP on
CREATE TEMP TABLE expected AS
SELECT -1::bigint AS id, repeat(md5('seed'), 300) AS payload
UNION ALL
SELECT i, repeat(md5(CASE WHEN :'updated'::boolean AND i = 1000 THEN 'updated' ELSE i::text END), 300)
FROM generate_series(1, 1000) i;
SELECT (SELECT count(*) FROM durability_probe.base) AS base,
       (SELECT count(*) FROM durability_probe.upstream) AS upstream \gset
\echo base=:base upstream=:upstream
SELECT :base::int = 1001 AS base_count_ok \gset
\if :base_count_ok
SELECT NOT EXISTS ((TABLE durability_probe.base EXCEPT ALL TABLE expected)
                   UNION ALL (TABLE expected EXCEPT ALL TABLE durability_probe.base)) AS base_ok \gset
\if :base_ok
\else
\echo committed load content was not preserved after crash
SELECT 1 / 0;
\endif
\else
\echo committed load rows were not preserved after crash
SELECT 1 / 0;
\endif
SELECT NOT EXISTS ((TABLE durability_probe.upstream EXCEPT ALL TABLE expected)
                   UNION ALL (TABLE expected EXCEPT ALL TABLE durability_probe.upstream)) AS upstream_ok \gset
\if :upstream_ok
\else
\echo reference load content was not preserved after crash
SELECT 1 / 0;
\endif
-- The UPDATE after the load touches neither of these.
CREATE TEMP TABLE expected_large AS
SELECT -1::bigint AS id, repeat(md5('seed'), 300) AS payload
UNION ALL SELECT i, repeat(md5(i::text), 300) FROM generate_series(1, 10000) i;
SELECT NOT EXISTS ((TABLE durability_probe.large EXCEPT ALL TABLE expected_large)
                   UNION ALL (TABLE expected_large EXCEPT ALL TABLE durability_probe.large))
       AS large_ok,
       NOT EXISTS ((TABLE durability_probe.untouched EXCEPT ALL TABLE expected_large)
                   UNION ALL (TABLE expected_large EXCEPT ALL TABLE durability_probe.untouched))
       AS untouched_ok \gset
\echo large_ok=:large_ok untouched_ok=:untouched_ok
\if :large_ok
\else
\echo load larger than the WAL since the checkpoint was not preserved after crash
SELECT 1 / 0;
\endif
\if :untouched_ok
\else
\echo load into a table not truncated since the checkpoint was not preserved after crash
SELECT 1 / 0;
\endif
SELECT bt_index_check(indexrelid, true) FROM pg_index
 WHERE indrelid IN ('durability_probe.base'::regclass, 'durability_probe.upstream'::regclass, 'durability_probe.large'::regclass,
                    'durability_probe.untouched'::regclass);
