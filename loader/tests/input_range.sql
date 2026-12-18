-- SKIP crosses whole frames and LIMIT ends inside a later frame.
CREATE TABLE direct.input_range (id bigint, payload text);
CREATE TABLE direct.input_range_ref (LIKE direct.input_range);
COPY (SELECT g, repeat('x', 64) FROM generate_series(1, 10000) g)
  TO '/tmp/direct-input-range.csv' WITH CSV;
\! seekzstdsep convert --frame-size 4096 /tmp/direct-input-range.csv

SELECT count AS pgb_range_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-input-range.csv', 'OUTPUT=direct.input_range_ref',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377']);
SELECT count AS ppbl_range_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-input-range.csv.seek.zst', 'OUTPUT=direct.input_range',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377',
  'PARALLEL_WORKERS=4', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.input_range EXCEPT ALL TABLE direct.input_range_ref) d) AS range_minus_ref,
  (SELECT count(*) FROM (TABLE direct.input_range_ref EXCEPT ALL TABLE direct.input_range) d) AS ref_minus_range;

-- Tolerated errors keep the ordered adoption path.
TRUNCATE direct.input_range, direct.input_range_ref;
SELECT count AS pgb_range_ordered_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-input-range.csv', 'OUTPUT=direct.input_range_ref',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377', 'PARSE_ERRORS=-1']);
SELECT count AS ppbl_range_ordered_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-input-range.csv.seek.zst', 'OUTPUT=direct.input_range',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377',
  'PARSE_ERRORS=-1', 'PARALLEL_WORKERS=4', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.input_range EXCEPT ALL TABLE direct.input_range_ref) d) AS range_ordered_minus_ref,
  (SELECT count(*) FROM (TABLE direct.input_range_ref EXCEPT ALL TABLE direct.input_range) d) AS ref_minus_range_ordered;

-- BUFFERED still inserts through the leader in input order.
TRUNCATE direct.input_range, direct.input_range_ref;
SELECT count AS pgb_range_buffered_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-input-range.csv', 'OUTPUT=direct.input_range_ref',
  'TYPE=CSV', 'WRITER=BUFFERED', 'SKIP=1700', 'LIMIT=1377']);
SELECT count AS ppbl_range_buffered_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-input-range.csv.seek.zst', 'OUTPUT=direct.input_range',
  'TYPE=CSV', 'WRITER=BUFFERED', 'SKIP=1700', 'LIMIT=1377', 'PARALLEL_WORKERS=4']);
SELECT
  (SELECT count(*) FROM (TABLE direct.input_range EXCEPT ALL TABLE direct.input_range_ref) d) AS range_buffered_minus_ref,
  (SELECT count(*) FROM (TABLE direct.input_range_ref EXCEPT ALL TABLE direct.input_range) d) AS ref_minus_range_buffered;

-- PARSE_ERRORS=0 still stops at the first error and keeps only earlier rows.
TRUNCATE direct.input_range, direct.input_range_ref;
COPY (SELECT CASE WHEN g = 2000 THEN 'bad' ELSE g::text END, repeat('x', 64)
      FROM generate_series(1, 10000) g)
  TO '/tmp/direct-input-range-bad.csv' WITH CSV;
\! seekzstdsep convert --frame-size 4096 /tmp/direct-input-range-bad.csv
SELECT count AS pgb_range_error_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-input-range-bad.csv', 'OUTPUT=direct.input_range_ref',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377', 'PARSE_ERRORS=0']);
SELECT count AS ppbl_range_error_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-input-range-bad.csv.seek.zst', 'OUTPUT=direct.input_range',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377',
  'PARSE_ERRORS=0', 'PARALLEL_WORKERS=4', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.input_range EXCEPT ALL TABLE direct.input_range_ref) d) AS range_error_minus_ref,
  (SELECT count(*) FROM (TABLE direct.input_range_ref EXCEPT ALL TABLE direct.input_range) d) AS ref_minus_range_error;

-- With tolerated errors LIMIT counts passing rows, not physical records.
TRUNCATE direct.input_range, direct.input_range_ref;
SELECT count AS pgb_range_reject_count FROM pgbulkload.pg_bulkload(ARRAY[
  'INPUT=/tmp/direct-input-range-bad.csv', 'OUTPUT=direct.input_range_ref',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377', 'PARSE_ERRORS=-1']);
SELECT count AS ppbl_range_reject_count FROM ppbl.load(ARRAY[
  'INPUT=/tmp/direct-input-range-bad.csv.seek.zst', 'OUTPUT=direct.input_range',
  'TYPE=CSV', 'WRITER=DIRECT', 'SKIP=1700', 'LIMIT=1377',
  'PARSE_ERRORS=-1', 'PARALLEL_WORKERS=4', 'RUN_RECORDS=1']);
SELECT
  (SELECT count(*) FROM (TABLE direct.input_range EXCEPT ALL TABLE direct.input_range_ref) d) AS range_reject_minus_ref,
  (SELECT count(*) FROM (TABLE direct.input_range_ref EXCEPT ALL TABLE direct.input_range) d) AS ref_minus_range_reject;
