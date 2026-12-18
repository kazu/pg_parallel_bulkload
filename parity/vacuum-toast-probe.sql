\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pageinspect;
CREATE EXTENSION IF NOT EXISTS amcheck;
SELECT reltoastrelid::regclass AS toast FROM pg_class WHERE oid = 'parity.actual'::regclass \gset
SELECT count(*) AS before_slots FROM generate_series(0,
 (pg_relation_size(:'toast'::regclass) / current_setting('block_size')::int)::int - 1) b,
 LATERAL heap_page_items(get_raw_page(:'toast', b)) h WHERE h.lp_flags = 1 \gset
VACUUM (VERBOSE) parity.actual;
SELECT count(*) AS after_slots FROM generate_series(0,
 (pg_relation_size(:'toast'::regclass) / current_setting('block_size')::int)::int - 1) b,
 LATERAL heap_page_items(get_raw_page(:'toast', b)) h WHERE h.lp_flags = 1 \gset
\echo toast slots before=:before_slots after=:after_slots
SELECT :'before_slots'::int > :'after_slots'::int AND :'after_slots'::int > 0
 AND (SELECT count(*) FROM parity.actual WHERE id = -1 AND label = repeat(md5('seed'), 300)) = 1
 AND (SELECT count(*) FROM parity.actual) = 1 AS ok \gset
\if :ok
\else
SELECT 1 / 0;
\endif
SELECT bt_index_check('parity.actual_pkey', true);
SELECT bt_index_check('parity.actual_label', true);
SELECT bt_index_check(indexrelid, true) FROM pg_index WHERE indrelid = :'toast'::regclass;
