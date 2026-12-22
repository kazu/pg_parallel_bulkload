\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS ppbl;
CREATE EXTENSION IF NOT EXISTS amcheck;
DROP SCHEMA IF EXISTS pg19_regression CASCADE;
CREATE SCHEMA pg19_regression;
CREATE TABLE pg19_regression.direct
    (id bigint PRIMARY KEY, label text NOT NULL, worker_pid integer NOT NULL);
CREATE TABLE pg19_regression.direct_parallel (id bigint PRIMARY KEY, label text NOT NULL);
CREATE TABLE pg19_regression.buffered (id bigint PRIMARY KEY, label text NOT NULL);
CREATE FUNCTION pg19_regression.identity(bigint, text)
RETURNS pg19_regression.direct
LANGUAGE sql STABLE PARALLEL SAFE
AS 'SELECT $1, $2, pg_backend_pid()';
SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-pg19-regression.csv.seek.zst',
    'OUTPUT=pg19_regression.direct_parallel', 'TYPE=CSV', 'WRITER=DIRECT',
    'PARALLEL_WORKERS=4', 'RUN_RECORDS=4'
]);
SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-pg19-regression.csv.seek.zst',
    'OUTPUT=pg19_regression.direct', 'TYPE=CSV', 'WRITER=DIRECT',
    'FILTER=pg19_regression.identity(bigint,text)', 'PARALLEL_WORKERS=4',
    'RUN_RECORDS=4'
]);
SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-pg19-regression.csv.seek.zst',
    'OUTPUT=pg19_regression.buffered', 'TYPE=CSV', 'WRITER=BUFFERED',
    'PARALLEL_WORKERS=4'
]);
SELECT bt_index_check('pg19_regression.direct_pkey'::regclass);
SELECT bt_index_check('pg19_regression.direct_parallel_pkey'::regclass);
SELECT bt_index_check('pg19_regression.buffered_pkey'::regclass);
DO $$
BEGIN
    IF (SELECT count(*) FROM pg19_regression.direct) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.direct
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) OR
        (SELECT count(DISTINCT worker_pid) FROM pg19_regression.direct) <> 4 THEN
        RAISE EXCEPTION 'DIRECT rows differ';
    END IF;
    IF (SELECT count(*) FROM pg19_regression.buffered) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.buffered
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) THEN
        RAISE EXCEPTION 'BUFFERED rows differ';
    END IF;
    IF (SELECT count(*) FROM pg19_regression.direct_parallel) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.direct_parallel
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) THEN
        RAISE EXCEPTION 'parallel DIRECT rows differ';
    END IF;
END;
$$;
