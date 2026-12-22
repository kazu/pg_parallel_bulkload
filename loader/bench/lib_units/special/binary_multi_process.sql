\set ON_ERROR_STOP on
-- Zero rows isolate the old ParallelWriterInit branch without consuming disk.
CREATE OR REPLACE FUNCTION special_probe.empty_rows()
RETURNS SETOF special_probe.target LANGUAGE SQL AS $$
    SELECT id, 'item-' || id::text FROM generate_series(1, 0) AS id
$$;
COPY (SELECT 1 WHERE false) TO PROGRAM
    'rm -f /tmp/ppbl-queue-binary-multi-process.bin /tmp/ppbl-queue-binary-multi-process.bin.ctl';
CREATE TABLE special_probe.mp_binary_empty_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.empty_rows()',
    'OUTPUT=/tmp/ppbl-queue-binary-multi-process.bin',
    'TYPE=FUNCTION', 'WRITER=BINARY', 'MULTI_PROCESS=YES'
]);
DO $$
BEGIN
    IF (SELECT count FROM special_probe.mp_binary_empty_result) <> 0 OR
       (pg_stat_file('/tmp/ppbl-queue-binary-multi-process.bin', true)).size IS NOT NULL OR
       (pg_stat_file('/tmp/ppbl-queue-binary-multi-process.bin.ctl', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'empty BINARY MULTI_PROCESS output mismatch';
    END IF;
END $$;
INSERT INTO special_probe.mp_results
SELECT 'binary_multi_empty', 'ok',
       encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                   r.duplicate_new, r.duplicate_old,
                   (pg_stat_file('/tmp/ppbl-queue-binary-multi-process.bin', true)).size IS NULL,
                   (pg_stat_file('/tmp/ppbl-queue-binary-multi-process.bin.ctl', true)).size IS NULL),
                   'UTF8'), 'hex'),
       GREATEST(r.duration, 1e-9), r.system_time + r.user_time
FROM special_probe.mp_binary_empty_result AS r;
