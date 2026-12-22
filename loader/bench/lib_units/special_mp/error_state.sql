\set ON_ERROR_STOP on
\pset null '<NULL>'
SET statement_timeout = '15s';
CREATE EXTENSION IF NOT EXISTS ppbl CASCADE;
DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_bulkload') THEN
        EXECUTE 'CREATE EXTENSION IF NOT EXISTS pg_bulkload';
    END IF;
END $$;
DROP SCHEMA IF EXISTS special_error_state CASCADE;
CREATE SCHEMA special_error_state;
CREATE TABLE special_error_state.target (id integer, label text);
CREATE FUNCTION special_error_state.one_row() RETURNS SETOF special_error_state.target
LANGUAGE sql AS $$ SELECT 1, 'item-1'::text $$;
CREATE TEMP TABLE special_error_samples
    (phase text, bin_size bigint, ctl_size bigint, child_pids integer[]);
COPY (SELECT 1 WHERE false) TO PROGRAM
    '/usr/bin/rm -f /tmp/ppbl-special-error-state.bin /tmp/ppbl-special-error-state.bin.ctl /tmp/ppbl-special-error-state-valid.bin /tmp/ppbl-special-error-state-valid.bin.ctl';
DO $$
DECLARE error_bin_size bigint;
        error_ctl_size bigint;
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=special_error_state.one_row()',
            'OUTPUT=/tmp/ppbl-special-error-state.bin',
            'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES'
        ]);
        RAISE EXCEPTION 'missing OUT_COL unexpectedly succeeded';
    EXCEPTION WHEN others THEN
        IF SQLSTATE <> '42804' OR
           SQLERRM <> 'function return row and target table row do not match' THEN
            RAISE EXCEPTION 'unexpected error: %, %', SQLSTATE, SQLERRM;
        END IF;
        error_bin_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin', true)).size;
        error_ctl_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin.ctl', true)).size;
        INSERT INTO special_error_samples
        SELECT 'handler', error_bin_size, error_ctl_size,
               (SELECT array_agg(pid ORDER BY pid) FROM pg_stat_activity
                 WHERE pid <> pg_backend_pid() AND datname = current_database()
                   AND backend_type = 'client backend');
    END;
END $$;
DO $$
DECLARE after_bin_size bigint;
        after_ctl_size bigint;
BEGIN
    after_bin_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin', true)).size;
    after_ctl_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin.ctl', true)).size;
    INSERT INTO special_error_samples
    SELECT 'after_do', after_bin_size, after_ctl_size,
           (SELECT array_agg(pid ORDER BY pid) FROM pg_stat_activity
             WHERE pid <> pg_backend_pid() AND datname = current_database()
               AND backend_type = 'client backend');
END $$;
DO $$
DECLARE attempts integer;
        final_bin_size bigint;
        final_ctl_size bigint;
BEGIN
    FOR attempts IN 1..100 LOOP
        PERFORM pg_stat_clear_snapshot();
        EXIT WHEN NOT EXISTS (
            SELECT 1 FROM pg_stat_activity
             WHERE pid <> pg_backend_pid() AND datname = current_database()
               AND backend_type = 'client backend');
        PERFORM pg_sleep(0.01);
    END LOOP;
    PERFORM pg_stat_clear_snapshot();
    final_bin_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin', true)).size;
    final_ctl_size := (pg_stat_file('/tmp/ppbl-special-error-state.bin.ctl', true)).size;
    INSERT INTO special_error_samples
    SELECT 'after_child', final_bin_size, final_ctl_size,
           (SELECT array_agg(pid ORDER BY pid) FROM pg_stat_activity
             WHERE pid <> pg_backend_pid() AND datname = current_database()
               AND backend_type = 'client backend');
    IF EXISTS (SELECT 1 FROM pg_stat_activity
                WHERE pid <> pg_backend_pid() AND datname = current_database()
                  AND backend_type = 'client backend') THEN
        RAISE EXCEPTION 'child backend did not exit within one second';
    END IF;
END $$;
TABLE special_error_samples;
DO $$ BEGIN
    IF (SELECT count(*) FROM special_error_samples) IS DISTINCT FROM 3 OR
       (SELECT count(DISTINCT phase) FROM special_error_samples) IS DISTINCT FROM 3 OR
       (SELECT count(*) FROM special_error_samples WHERE phase = 'after_child') IS DISTINCT FROM 1 THEN
        RAISE EXCEPTION 'missing or duplicate error-state observation';
    END IF;
    IF EXISTS (SELECT 1 FROM special_error_samples WHERE phase = 'after_child'
               AND (bin_size IS NOT NULL OR ctl_size IS NOT NULL OR child_pids IS NOT NULL)) THEN
        RAISE EXCEPTION 'error left a binary file or child backend after child exit';
    END IF;
END $$;
CREATE TABLE special_error_state.valid_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_error_state.one_row()',
    'OUTPUT=/tmp/ppbl-special-error-state-valid.bin',
    'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES',
    'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)'
]);
DO $$ BEGIN
    IF (SELECT count FROM special_error_state.valid_result) IS DISTINCT FROM 1 OR
       encode(pg_read_binary_file('/tmp/ppbl-special-error-state-valid.bin'), 'hex')
         IS DISTINCT FROM '010000006974656d2d3120202020202020202020' OR
       (pg_stat_file('/tmp/ppbl-special-error-state-valid.bin.ctl', true)).size IS NULL THEN
        RAISE EXCEPTION 'following valid binary load failed';
    END IF;
END $$;
SELECT count, octet_length(pg_read_binary_file('/tmp/ppbl-special-error-state-valid.bin')) AS bytes,
       (pg_stat_file('/tmp/ppbl-special-error-state-valid.bin.ctl', true)).size AS ctl_bytes
FROM special_error_state.valid_result;
