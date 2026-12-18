-- Expression values, NULLs, INCLUDE columns
-- and long common prefixes must survive frame boundaries.
CREATE TABLE direct.run_indexes (
  id bigint PRIMARY KEY, label text, payload text, amount numeric
);
CREATE INDEX run_indexes_text ON direct.run_indexes (label COLLATE "C", id) INCLUDE (payload);
CREATE INDEX run_indexes_expr ON direct.run_indexes (lower(label), id) INCLUDE (payload)
  WHERE id % 3 = 0;
CREATE INDEX run_indexes_numeric ON direct.run_indexes (amount DESC NULLS FIRST);
CREATE INDEX run_indexes_tail_expr ON direct.run_indexes (id, upper(label)) INCLUDE (payload);
CREATE INDEX run_indexes_icu ON direct.run_indexes (label COLLATE coll.und);
CREATE INDEX run_indexes_icu_expr ON direct.run_indexes (lower(label) COLLATE coll.und);
CREATE TABLE direct.run_indexes_ref (LIKE direct.run_indexes INCLUDING INDEXES);
COPY (
  SELECT g, CASE WHEN g % 17 = 0 THEN NULL ELSE repeat('SharedPrefix', 3) || g::text END,
         repeat(md5(g::text), 4),
         CASE WHEN g % 19 = 0 THEN NULL ELSE (g % 31)::numeric + g::numeric / 1000000 END
  FROM generate_series(1, 8192) g
) TO '/tmp/direct-run_indexes.csv' WITH CSV;
\! seekzstdsep convert --frame-size 262144 /tmp/direct-run_indexes.csv

SELECT count AS pgb_run_indexes_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-run_indexes.csv', 'OUTPUT=direct.run_indexes_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_run_indexes_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-run_indexes.csv.seek.zst', 'OUTPUT=direct.run_indexes', 'TYPE=CSV',
  'WRITER=DIRECT', 'PARALLEL_WORKERS=3', 'RUN_RECORDS=1', 'EXTENT_BLOCKS=16']);
SELECT
  (SELECT count(*) FROM (TABLE direct.run_indexes EXCEPT ALL TABLE direct.run_indexes_ref) d) AS run_indexes_minus_ref,
  (SELECT count(*) FROM (TABLE direct.run_indexes_ref EXCEPT ALL TABLE direct.run_indexes) d) AS ref_minus_run_indexes,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_pkey', heapallindexed => true, rootdescend => true)) AS run_indexes_pk_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_text', heapallindexed => true, rootdescend => true)) AS run_indexes_text_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_tail_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_tail_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_icu', heapallindexed => true, rootdescend => true)) AS run_indexes_icu_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_icu_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_icu_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_numeric', heapallindexed => true, rootdescend => true)) AS run_indexes_numeric_check;

-- Compare the same input and indexes with a single final run.
TRUNCATE direct.run_indexes, direct.run_indexes_ref;
SELECT count AS pgb_run_indexes_held_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-run_indexes.csv', 'OUTPUT=direct.run_indexes_ref', 'TYPE=CSV', 'WRITER=DIRECT']);
SELECT count AS ppbl_run_indexes_held_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-run_indexes.csv.seek.zst', 'OUTPUT=direct.run_indexes', 'TYPE=CSV',
  'WRITER=DIRECT', 'PARALLEL_WORKERS=1', 'RUN_RECORDS=1000000000', 'EXTENT_BLOCKS=16']);
SELECT
  (SELECT count(*) FROM (TABLE direct.run_indexes EXCEPT ALL TABLE direct.run_indexes_ref) d) AS run_indexes_held_minus_ref,
  (SELECT count(*) FROM (TABLE direct.run_indexes_ref EXCEPT ALL TABLE direct.run_indexes) d) AS ref_minus_run_indexes_held,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_pkey', heapallindexed => true, rootdescend => true)) AS run_indexes_held_pk_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_text', heapallindexed => true, rootdescend => true)) AS run_indexes_held_text_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_held_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_tail_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_held_tail_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_icu', heapallindexed => true, rootdescend => true)) AS run_indexes_held_icu_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_icu_expr', heapallindexed => true, rootdescend => true)) AS run_indexes_held_icu_expr_check,
  (SELECT count(*) FROM bt_index_parent_check('direct.run_indexes_numeric', heapallindexed => true, rootdescend => true)) AS run_indexes_held_numeric_check;
