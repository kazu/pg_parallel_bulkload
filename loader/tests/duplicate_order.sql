-- Equal keys have different payloads across workers and frame-counted runs.
-- Compare the surviving rows with pg_bulkload for both policies.
CREATE TABLE direct.order_dup (id bigint PRIMARY KEY, payload text);
CREATE TABLE direct.order_ref (LIKE direct.order_dup INCLUDING INDEXES);
COPY (SELECT g % 128, g::text || repeat('x', 96)
      FROM generate_series(1, 8192) g) TO '/tmp/direct-order.csv' WITH CSV;
\! seekzstdsep convert --frame-size 16384 /tmp/direct-order.csv

SELECT count AS pgb_order_new_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-order.csv', 'OUTPUT=direct.order_ref', 'TYPE=CSV',
  'WRITER=DIRECT', 'DUPLICATE_ERRORS=10000', 'ON_DUPLICATE_KEEP=NEW']);
SELECT count AS ppbl_order_new_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-order.csv.seek.zst', 'OUTPUT=direct.order_dup', 'TYPE=CSV',
  'WRITER=DIRECT', 'DUPLICATE_ERRORS=10000', 'ON_DUPLICATE_KEEP=NEW',
  'PARALLEL_WORKERS=3', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.order_dup EXCEPT ALL TABLE direct.order_ref) d) AS order_new_minus_ref,
  (SELECT count(*) FROM (TABLE direct.order_ref EXCEPT ALL TABLE direct.order_dup) d) AS ref_minus_order_new,
  (SELECT count(*) FROM bt_index_parent_check('direct.order_dup_pkey', heapallindexed => true, rootdescend => true)) AS order_new_index_check;

TRUNCATE direct.order_dup, direct.order_ref;
SELECT count AS pgb_order_old_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-order.csv', 'OUTPUT=direct.order_ref', 'TYPE=CSV',
  'WRITER=DIRECT', 'DUPLICATE_ERRORS=10000', 'ON_DUPLICATE_KEEP=OLD']);
SELECT count AS ppbl_order_old_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-order.csv.seek.zst', 'OUTPUT=direct.order_dup', 'TYPE=CSV',
  'WRITER=DIRECT', 'DUPLICATE_ERRORS=10000', 'ON_DUPLICATE_KEEP=OLD',
  'PARALLEL_WORKERS=3', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.order_dup EXCEPT ALL TABLE direct.order_ref) d) AS order_old_minus_ref,
  (SELECT count(*) FROM (TABLE direct.order_ref EXCEPT ALL TABLE direct.order_dup) d) AS ref_minus_order_old,
  (SELECT count(*) FROM bt_index_parent_check('direct.order_dup_pkey', heapallindexed => true, rootdescend => true)) AS order_old_index_check;
