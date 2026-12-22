\set ON_ERROR_STOP on
DO $$
DECLARE
    fixture text;
    source regclass;
    expected text;
    actual text;
BEGIN
    FOR fixture, source, expected IN
        SELECT * FROM (VALUES
            ('ordinary', 'tuple_probe.ordinary'::regclass, '42,plain'),
            ('empty', 'tuple_probe.empty_value'::regclass, '""'),
            ('null', 'tuple_probe.null_value'::regclass, ''),
            ('special', 'tuple_probe.special'::regclass, $expected$"a,""b\\c (x)"$expected$),
            ('dropped', 'tuple_probe.dropped'::regclass, '7,z')
        ) AS cases(fixture, source, expected)
    LOOP
        SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
          INTO STRICT actual
          FROM probe_tuple_to_cstring(source, 1);
        IF actual IS DISTINCT FROM expected THEN
            RAISE EXCEPTION 'formatter % differs: expected %, got %',
                fixture, expected, actual;
        END IF;
    END LOOP;
END;
$$;
