\set ON_ERROR_STOP on
-- Diagnostic sidecar. Compare object_kind/object_name/present/bytes across
-- variants; OIDs identify objects within one DB and can differ across DBs.
COPY (
  WITH target AS (
    SELECT c.oid, c.reltoastrelid
    FROM pg_class c
    WHERE c.oid = 'writer_probe.target'::regclass
  ), lsf AS (
    SELECT current_setting('data_directory') || '/pg_bulkload/' ||
           (SELECT oid::text FROM pg_database WHERE datname = current_database()) ||
           '.' || (SELECT oid::text FROM target) || '.loadstatus' AS path
  ), objects AS (
    SELECT 'heap'::text AS object_kind, 'writer_probe.target'::text AS object_name,
           oid, true AS present, pg_relation_size(oid) AS bytes FROM target
    UNION ALL
    SELECT 'index', c.relname, c.oid, true, pg_relation_size(c.oid)
    FROM target t JOIN pg_index i ON i.indrelid = t.oid
                  JOIN pg_class c ON c.oid = i.indexrelid
    UNION ALL
    SELECT 'toast', 'writer_probe.target toast', reltoastrelid,
           reltoastrelid <> 0::oid,
           CASE WHEN reltoastrelid <> 0::oid THEN pg_relation_size(reltoastrelid::regclass) ELSE 0 END
    FROM target
    UNION ALL
    SELECT 'toast_index', 'writer_probe.target toast index', c.oid, true, pg_relation_size(c.oid)
    FROM target t JOIN pg_index i ON i.indrelid = t.reltoastrelid
                  JOIN pg_class c ON c.oid = i.indexrelid
    UNION ALL
    SELECT 'loadstatus', 'writer_probe.target.loadstatus', NULL::oid,
           (pg_stat_file(path, true)).size IS NOT NULL,
           coalesce((pg_stat_file(path, true)).size, 0)
    FROM lsf
  )
  SELECT 'writer_direct' AS fixture, :'variant' AS variant, :rep::integer AS rep,
         object_kind, object_name, oid, present, bytes
  FROM objects ORDER BY object_kind, object_name
) TO STDOUT WITH CSV;
