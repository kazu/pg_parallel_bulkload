DO $$
DECLARE actual text;
DECLARE forced text;
BEGIN
    SELECT output_hex INTO STRICT actual FROM ppbl_probe_csv_reader(
        'unit_csv.fixture'::regclass::integer,
        '/tmp/ppbl-unit-csv-multiline.csv', 0, 'NULL', false, 0, 1, 'next');
    IF right(actual, 32) IS DISTINCT FROM '04000000000000000000000000000000' THEN
        RAISE EXCEPTION 'CSV multiline or quoted NULL lost rows: %', actual;
    END IF;
    SELECT output_hex INTO STRICT forced FROM ppbl_probe_csv_reader(
        'unit_csv.fixture'::regclass::integer,
        '/tmp/ppbl-unit-csv-multiline.csv', 0, 'NULL', true, 0, 1, 'next');
    IF forced IS NOT DISTINCT FROM actual
       OR right(forced, 32) IS DISTINCT FROM right(actual, 32) THEN
        RAISE EXCEPTION 'CSV FORCE_NOT_NULL did not change the unquoted NULL';
    END IF;
    SELECT output_hex INTO STRICT actual FROM ppbl_probe_csv_reader(
        'unit_csv.fixture'::regclass::integer,
        '/tmp/ppbl-unit-csv-skip.csv', 1, 'NULL', false, 0, 1, 'next');
    IF right(actual, 32) IS DISTINCT FROM '02000000000000000100000000000000' THEN
        RAISE EXCEPTION 'CSV SKIP failed: %', actual;
    END IF;
    SELECT output_hex INTO STRICT actual FROM ppbl_probe_csv_reader(
        'unit_csv.fixture'::regclass::integer,
        '/tmp/ppbl-unit-csv-bad.csv', 0, 'NULL', false, 1, 1, 'next');
    IF right(actual, 32) IS DISTINCT FROM '02000000000000000000000000000000' THEN
        RAISE EXCEPTION 'CSV parse error recovery failed: %', actual;
    END IF;
    IF pg_read_file('/tmp/ppbl-unit-csv.bad') IS DISTINCT FROM E'x,b\n' THEN
        RAISE EXCEPTION 'CSV parse badfile differs';
    END IF;
    BEGIN
        PERFORM ppbl_probe_csv_reader(
            'unit_csv.fixture'::regclass::integer,
            'relative.csv', 0, 'NULL', false, 0, 1, 'init');
        RAISE EXCEPTION 'CSV Reader accepted a relative INPUT';
    EXCEPTION WHEN invalid_parameter_value THEN
        NULL;
    END;
END $$;
