-- A removed duplicate's bad-file row uses pg_bulkload's tuple formatter.
-- Check empty text, NULL, quotes, backslashes, parentheses, commas, and space.
\! rm -f /tmp/direct-dup-format.csv /tmp/direct-dup-format.csv.seek.zst /tmp/direct-dup-format-pgb.dup /tmp/direct-dup-format-ppbl.dup
CREATE TABLE direct.dup_format (id integer PRIMARY KEY, label text);
CREATE TABLE direct.dup_format_ref (LIKE direct.dup_format INCLUDING INDEXES);
INSERT INTO direct.dup_format VALUES
  (1, ''),
  (2, NULL),
  (3, E'a,"b\\c'),
  (4, '(x), y');
INSERT INTO direct.dup_format_ref SELECT * FROM direct.dup_format;
COPY (SELECT id, 'new'::text FROM generate_series(1, 4) id)
  TO '/tmp/direct-dup-format.csv' WITH CSV;
\! seekzstdsep convert --frame-size 1048576 /tmp/direct-dup-format.csv

SELECT count AS pgb_dup_format_count
  FROM pgbulkload.pg_bulkload(ARRAY[
    'INPUT=/tmp/direct-dup-format.csv', 'OUTPUT=direct.dup_format_ref',
    'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=10',
    'ON_DUPLICATE_KEEP=NEW',
    'DUPLICATE_BADFILE=/tmp/direct-dup-format-pgb.dup']);
SELECT count AS ppbl_dup_format_count
  FROM ppbl.load(ARRAY[
    'INPUT=/tmp/direct-dup-format.csv.seek.zst', 'OUTPUT=direct.dup_format',
    'TYPE=CSV', 'WRITER=DIRECT', 'DUPLICATE_ERRORS=10',
    'ON_DUPLICATE_KEEP=NEW', 'PARALLEL_WORKERS=2',
    'DUPLICATE_BADFILE=/tmp/direct-dup-format-ppbl.dup']);
SELECT direct.same_dup_file(
    '/tmp/direct-dup-format-ppbl.dup',
    '/tmp/direct-dup-format-pgb.dup') AS dup_format_same_badfile,
  (SELECT count(*) FROM (
     TABLE direct.dup_format EXCEPT ALL TABLE direct.dup_format_ref
   ) diff) AS dup_format_minus_ref;
