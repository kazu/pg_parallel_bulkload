DO $$
BEGIN
    IF (SELECT status FROM ppbl_probe_reader_settings(
        'CSV', 'INPUT=/dev/null', 1)) IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'Reader settings probe failed';
    END IF;
END
$$;
