\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION special_probe.one_row()
RETURNS SETOF special_probe.target LANGUAGE SQL AS $$
    SELECT 1, 'item-1'
$$;
COPY (SELECT 1 WHERE false) TO PROGRAM
    'rm -f /tmp/ppbl-queue-binary-one-row.bin /tmp/ppbl-queue-binary-one-row.bin.ctl /tmp/ppbl-queue-binary-one-row-valid.bin /tmp/ppbl-queue-binary-one-row-valid.bin.ctl';
DO $$
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=special_probe.one_row()',
            'OUTPUT=/tmp/ppbl-queue-binary-one-row.bin',
            'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES'
        ]);
        RAISE EXCEPTION 'expected BINARY MULTI_PROCESS missing OUT_COL error';
    EXCEPTION WHEN others THEN
        IF SQLERRM = 'expected BINARY MULTI_PROCESS missing OUT_COL error' THEN
            RAISE;
        END IF;
        IF SQLSTATE <> '42804' THEN
            RAISE EXCEPTION 'unexpected BINARY MULTI_PROCESS error: %, %', SQLSTATE, SQLERRM;
        END IF;
        INSERT INTO special_probe.mp_results VALUES
            ('binary_multi_missing_out_col', 'error',
             encode(convert_to(concat_ws('|', SQLSTATE, SQLERRM,
                         (pg_stat_file('/tmp/ppbl-queue-binary-one-row.bin', true)).size IS NULL,
                         (pg_stat_file('/tmp/ppbl-queue-binary-one-row.bin.ctl', true)).size IS NULL),
                         'UTF8'), 'hex'),
             1e-9, 0);
    END;
END $$;

CREATE TABLE special_probe.mp_binary_one_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.one_row()',
    'OUTPUT=/tmp/ppbl-queue-binary-one-row-valid.bin',
    'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES',
    'OUT_COL=INTEGER', 'OUT_COL=CHAR(16)'
]);
DO $$
BEGIN
    IF (SELECT count FROM special_probe.mp_binary_one_result) <> 1 OR
       octet_length(pg_read_binary_file('/tmp/ppbl-queue-binary-one-row-valid.bin')) <> 20 OR
       (pg_stat_file('/tmp/ppbl-queue-binary-one-row-valid.bin.ctl', true)).size IS NULL THEN
        RAISE EXCEPTION 'valid BINARY MULTI_PROCESS output mismatch';
    END IF;
END $$;
INSERT INTO special_probe.mp_results
SELECT 'binary_multi_one_row', 'ok',
       encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                   r.duplicate_new, r.duplicate_old,
                   octet_length(pg_read_binary_file('/tmp/ppbl-queue-binary-one-row-valid.bin')),
                   octet_length(pg_read_binary_file('/tmp/ppbl-queue-binary-one-row-valid.bin.ctl'))),
                   'UTF8'), 'hex') ||
       encode(pg_read_binary_file('/tmp/ppbl-queue-binary-one-row-valid.bin'), 'hex') ||
       encode(pg_read_binary_file('/tmp/ppbl-queue-binary-one-row-valid.bin.ctl'), 'hex'),
       GREATEST(r.duration, 1e-9), r.system_time + r.user_time
FROM special_probe.mp_binary_one_result AS r;
