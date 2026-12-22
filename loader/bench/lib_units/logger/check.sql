\set ON_ERROR_STOP on
DO $$
DECLARE
    actual text;
    path text;
BEGIN
    path := format('/tmp/ppbl-unit-logger-check-%s-%s.log', pg_backend_pid(), txid_current());
    SELECT output_hex INTO STRICT actual
    FROM ppbl_probe_logger(path, false, false, 17, 'one line', 1);
    IF actual IS DISTINCT FROM encode(convert_to(E'one line0000\n', current_setting('server_encoding')), 'hex') THEN
        RAISE EXCEPTION 'logger output differs: %', actual;
    END IF;

    path := format('/tmp/ppbl-unit-logger-suppressed-%s-%s.log', pg_backend_pid(), txid_current());
    SELECT output_hex INTO STRICT actual
    FROM ppbl_probe_logger(path, true, true, 17, 'not written', 1);
    IF actual IS DISTINCT FROM '' THEN
        RAISE EXCEPTION 'writer INFO was logged: %', actual;
    END IF;

    BEGIN
        PERFORM * FROM ppbl_probe_logger('relative.log', false, false, 17, 'invalid', 1);
        RAISE EXCEPTION 'relative LOGFILE was accepted';
    EXCEPTION WHEN invalid_parameter_value THEN
        IF SQLERRM <> 'relative path not allowed for LOGFILE: relative.log' THEN
            RAISE EXCEPTION 'relative LOGFILE diagnostic differs: %', SQLERRM;
        END IF;
    END;

    path := format('/tmp/ppbl-unit-lsf-check-%s-%s', pg_backend_pid(), txid_current());
    SELECT output_hex INTO STRICT actual FROM ppbl_probe_lsf_directory(path, false);
    IF actual IS DISTINCT FROM encode(convert_to('directory=true mode=700', 'UTF8'), 'hex') THEN
        RAISE EXCEPTION 'new LSF directory differs: %', actual;
    END IF;
END;
$$;
