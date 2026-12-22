-- Untimed BINARY + MULTI_PROCESS error and recovery contract.
-- Run the same SQL on PG18 legacy, the failing Rust image, and the fixed image.
-- The failing image must stop here with a client connection loss; either
-- successful image must preserve the old 42804 and complete the next load.
\set ON_ERROR_STOP on
SET statement_timeout = '15s';
SET lock_timeout = '5s';
CREATE EXTENSION IF NOT EXISTS ppbl CASCADE;
DROP SCHEMA IF EXISTS special_binary_mp_contract CASCADE;
CREATE SCHEMA special_binary_mp_contract;
CREATE TABLE special_binary_mp_contract.target (id integer, label text);
CREATE FUNCTION special_binary_mp_contract.one_row()
RETURNS SETOF special_binary_mp_contract.target LANGUAGE SQL AS $$
    SELECT 1, 'item-1'::text
$$;
CREATE TEMP TABLE special_binary_mp_caller AS SELECT pg_backend_pid() AS pid;
COPY (SELECT 1 WHERE false) TO PROGRAM
    '/usr/bin/rm -f /tmp/ppbl-special-binary-mp-error.bin /tmp/ppbl-special-binary-mp-error.bin.ctl /tmp/ppbl-special-binary-mp-valid.bin /tmp/ppbl-special-binary-mp-valid.bin.ctl';

DO $$
DECLARE attempts integer;
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=special_binary_mp_contract.one_row()',
            'OUTPUT=/tmp/ppbl-special-binary-mp-error.bin',
            'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES'
        ]);
        RAISE EXCEPTION 'missing OUT_COL unexpectedly succeeded';
    EXCEPTION WHEN others THEN
        IF SQLERRM = 'missing OUT_COL unexpectedly succeeded' THEN
            RAISE;
        END IF;
        IF SQLSTATE <> '42804' OR
           SQLERRM <> 'function return row and target table row do not match' THEN
            RAISE EXCEPTION 'unexpected BINARY MULTI_PROCESS error: %, %', SQLSTATE, SQLERRM;
        END IF;
    END;
    IF (SELECT pid FROM special_binary_mp_caller) <> pg_backend_pid() THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS error changed caller backend';
    END IF;
    FOR attempts IN 1..100 LOOP
        EXIT WHEN (pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin', true)).size IS NULL AND
                  COALESCE((pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin.ctl', true)).size, 0) = 0;
        PERFORM pg_sleep(0.01);
    END LOOP;
    IF (pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin', true)).size IS NOT NULL OR
       COALESCE((pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin.ctl', true)).size, 0) <> 0 THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS error file state changed';
    END IF;
END $$;

CREATE TABLE special_binary_mp_contract.result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_binary_mp_contract.one_row()',
    'OUTPUT=/tmp/ppbl-special-binary-mp-valid.bin',
    'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES',
    'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)'
]);
DO $$
DECLARE
    data bytea;
BEGIN
    IF (SELECT pid FROM special_binary_mp_caller) <> pg_backend_pid() THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS success changed caller backend';
    END IF;
    IF (SELECT count FROM special_binary_mp_contract.result) <> 1 THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS loaded wrong row count';
    END IF;
    data := pg_read_binary_file('/tmp/ppbl-special-binary-mp-valid.bin');
    IF octet_length(data) <> 20 OR
       substring(data from 5 for 6) <> convert_to('item-1', 'UTF8') OR
       (pg_stat_file('/tmp/ppbl-special-binary-mp-valid.bin.ctl', true)).size IS NULL THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS valid output mismatch';
    END IF;
    IF (pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin', true)).size IS NOT NULL OR
       (pg_stat_file('/tmp/ppbl-special-binary-mp-error.bin.ctl', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'BINARY MULTI_PROCESS error files survived the following load';
    END IF;
END $$;
SELECT encode(pg_read_binary_file('/tmp/ppbl-special-binary-mp-valid.bin'), 'hex') AS data_hex,
       encode(pg_read_binary_file('/tmp/ppbl-special-binary-mp-valid.bin.ctl'), 'hex') AS ctl_hex;
