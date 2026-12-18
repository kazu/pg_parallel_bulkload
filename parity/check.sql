\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_visibility;
SET enable_indexscan=off;
SET enable_indexonlyscan=off;
SET enable_bitmapscan=off;
SELECT NOT EXISTS ((TABLE :target EXCEPT ALL TABLE :reference)
                   UNION ALL (TABLE :reference EXCEPT ALL TABLE :target)) AS same_content \gset
\if :same_content
\else
DO $$ BEGIN RAISE EXCEPTION 'content mismatch'; END $$;
\endif
SELECT NOT EXISTS (SELECT FROM :target WHERE id IS NULL OR label IS NULL OR bucket IS NULL OR bucket < 0)
       AND NOT EXISTS (SELECT id FROM :target GROUP BY id HAVING count(*) > 1) AS valid_constraints \gset
\if :valid_constraints
\else
DO $$ BEGIN RAISE EXCEPTION 'constraint violation'; END $$;
\endif
SELECT count(*) AS rows FROM :target;
SELECT * FROM pg_visibility_map_summary(:'target'::regclass);
SELECT count(*) FILTER (WHERE all_visible) AS visible_pages,
       count(*) FILTER (WHERE all_frozen) AS frozen_pages,
       count(*) FILTER (WHERE pd_all_visible) AS header_visible_pages
FROM pg_visibility(:'target'::regclass);
SELECT relfrozenxid, age(relfrozenxid) FROM pg_class WHERE oid = :'target'::regclass;
SELECT NOT EXISTS (SELECT FROM pg_check_visible(:'target'::regclass))
       AND NOT EXISTS (SELECT FROM pg_check_frozen(:'target'::regclass)) AS valid_visibility \gset
\if :valid_visibility
\else
DO $$ BEGIN RAISE EXCEPTION 'invalid visibility or frozen bit'; END $$;
\endif
SET enable_seqscan=off;
SET enable_indexscan=on;
SET enable_indexonlyscan=on;
SELECT (SELECT count(*) FROM :target WHERE id >= -1) =
       (SELECT count(*) FROM :reference WHERE id >= -1)
   AND (SELECT count(*) FROM :target WHERE label >= '') =
       (SELECT count(*) FROM :reference WHERE label >= '')
   AND (SELECT count(*) FROM :target WHERE lower(label) >= '') =
       (SELECT count(*) FROM :reference WHERE lower(label) >= '')
   AND (SELECT count(*) FROM :target WHERE bucket < 5) =
       (SELECT count(*) FROM :reference WHERE bucket < 5) AS valid_index_scans \gset
\if :valid_index_scans
\else
DO $$ BEGIN RAISE EXCEPTION 'index scan count mismatch'; END $$;
\endif
