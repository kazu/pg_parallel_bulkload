\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS function_toast_contract CASCADE;
CREATE SCHEMA function_toast_contract;
CREATE TABLE function_toast_contract.target (id integer, label text);
CREATE TABLE function_toast_contract.holder (payload function_toast_contract.target);
ALTER TABLE function_toast_contract.holder ALTER COLUMN payload SET STORAGE EXTERNAL;
INSERT INTO function_toast_contract.holder
SELECT ROW(1, string_agg(md5(n::text), '' ORDER BY n))::function_toast_contract.target
FROM generate_series(1, 256) AS gs(n);

DO $$
DECLARE
    toast_table regclass;
    chunks bigint;
BEGIN
    SELECT NULLIF(reltoastrelid, 0)::regclass INTO toast_table
    FROM pg_class WHERE oid = 'function_toast_contract.holder'::regclass;
    IF toast_table IS NULL THEN
        RAISE EXCEPTION 'fixture has no TOAST table';
    END IF;
    EXECUTE format('SELECT count(*) FROM %s', toast_table) INTO chunks;
    IF chunks = 0 THEN
        RAISE EXCEPTION 'fixture composite was not stored externally';
    END IF;
END $$;

CREATE FUNCTION function_toast_contract.rows()
RETURNS SETOF function_toast_contract.target LANGUAGE SQL AS $$
    SELECT payload FROM function_toast_contract.holder
$$;
CREATE TABLE function_toast_contract.output (id integer, label text);
CREATE TABLE function_toast_contract.load_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=function_toast_contract.rows()',
    'OUTPUT=function_toast_contract.output',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'TRUNCATE=YES'
]);

DO $$
BEGIN
    IF (SELECT count(*) FROM function_toast_contract.output) <> 1
        OR NOT EXISTS (
            SELECT FROM function_toast_contract.output o
            JOIN function_toast_contract.holder h
            ON o.id = (h.payload).id AND o.label = (h.payload).label
        )
    THEN
        RAISE EXCEPTION 'TOASTed composite load differs from source';
    END IF;
    IF (SELECT count FROM function_toast_contract.load_result) IS DISTINCT FROM 1 THEN
        RAISE EXCEPTION 'TOASTed composite load count differs';
    END IF;
END $$;
