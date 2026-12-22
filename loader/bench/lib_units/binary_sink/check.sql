\set ON_ERROR_STOP on
DO $$
DECLARE
    data bytea := pg_read_binary_file('/tmp/ppbl-unit-binary/output.bin');
    ctl text := pg_read_file('/tmp/ppbl-unit-binary/output.bin.ctl');
BEGIN
    IF (SELECT count(*) FROM binary_probe.measure) <> 3 THEN
        RAISE EXCEPTION 'BINARY writer did not report three stages';
    END IF;
    IF (SELECT bool_and(duplicate_new = 0 AND duplicate_old = 0)
        FROM binary_probe.measure) IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'BINARY writer duplicate counters differ';
    END IF;
    IF length(data) <> 10000000 OR get_byte(data, 0) <> 1
       OR get_byte(data, 1) <> 0 OR get_byte(data, 2) <> 0
       OR get_byte(data, 3) <> 0
       OR substring(data FROM 5 FOR 6) <> convert_to('item-0', 'UTF8')
       OR substring(data FROM 9999985 FOR 11) <> convert_to('item-499999', 'UTF8') THEN
        RAISE EXCEPTION 'BINARY output bytes differ';
    END IF;
    IF position('INPUT = /tmp/ppbl-unit-binary/output.bin' IN ctl) = 0
       OR position('TYPE = BINARY' IN ctl) = 0
       OR position('COL = INTEGER (4)' IN ctl) = 0
       OR position('COL = CHAR (16)' IN ctl) = 0 THEN
        RAISE EXCEPTION 'BINARY control file differs';
    END IF;
END $$;
