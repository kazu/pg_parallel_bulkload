DO $$
DECLARE actual text;
BEGIN
    SELECT output_hex INTO STRICT actual FROM ppbl_probe_file_source(
        'unit_source.fixture'::regclass::integer,
        '/tmp/ppbl-unit-source.csv', 3, 1, 'read');
    IF actual IS DISTINCT FROM '03000000312c61030000000a322c02000000620a00000000cc' THEN
        RAISE EXCEPTION 'FILE Source read sizes, bytes, EOF or close differ: %', actual;
    END IF;
    IF (SELECT status FROM ppbl_probe_file_source(
        'unit_source.fixture'::regclass::integer,
        '/tmp/ppbl-unit-source.csv', 16, 1, 'close')) IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'FILE Source close failed';
    END IF;
    BEGIN
        PERFORM ppbl_probe_file_source(
            'unit_source.fixture'::regclass::integer,
            'relative.csv', 3, 1, 'read');
        RAISE EXCEPTION 'FILE Source accepted a relative INPUT';
    EXCEPTION WHEN invalid_parameter_value THEN
        NULL;
    END;
END $$;
