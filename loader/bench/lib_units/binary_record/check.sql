DO $$
DECLARE
    detail text;
BEGIN
    IF (SELECT status FROM ppbl_probe_binary_record(
        'ppbl_probe_record_text'::regclass::oid::integer,
        'CHAR(4)', '41422020', 1)) IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'Binary record probe failed';
    END IF;
    BEGIN
        PERFORM * FROM ppbl_probe_binary_record(
            'ppbl_probe_record_int'::regclass::oid::integer,
            'CHAR(4)', '41424344', 1);
        RAISE EXCEPTION 'expected integer conversion failure';
    EXCEPTION WHEN invalid_text_representation THEN
        GET STACKED DIAGNOSTICS detail = MESSAGE_TEXT;
        IF detail IS NULL OR detail NOT LIKE 'invalid input syntax for type integer:%' THEN
            RAISE EXCEPTION 'unexpected conversion error: %', detail;
        END IF;
    END;
END
$$;

-- A real column stores the four input bytes at the end of the tuple image.
DO $$
DECLARE
    relid integer := 'ppbl_probe_record_float'::regclass::oid::integer;
    null_tuple text;
    mismatches text;
BEGIN
    SELECT p.output_hex INTO STRICT null_tuple
    FROM ppbl_probe_binary_record(relid, 'CHAR(4) NULLIF ''NULL''', '4e554c4c', 1) AS p
    WHERE p.status = 'ok';

    SELECT string_agg(f.name, ', ' ORDER BY f.name) INTO mismatches
    FROM (VALUES
        ('positive signaling NaN', 'FLOAT', '4523a17f', '4523a17f'),
        ('negative signaling NaN', 'FLOAT', '4523a1ff', '4523a1ff'),
        ('quiet NaN payload', 'FLOAT', '4523e17f', '4523e17f'),
        ('negative zero', 'FLOAT', '00000080', '00000080'),
        ('positive subnormal', 'FLOAT', '01000000', '01000000'),
        ('finite real', 'FLOAT', '0000803f', '0000803f'),
        ('double to real', 'DOUBLE', '000000000000f03f', '0000803f'),
        ('matching NULLIF', 'FLOAT NULLIF 4523A17F', '4523a17f', NULL)
    ) AS f(name, col, input_hex, expected)
    LEFT JOIN LATERAL ppbl_probe_binary_record(relid, f.col, f.input_hex, 1) AS p ON true
    WHERE p.status IS DISTINCT FROM 'ok'
       OR CASE WHEN f.expected IS NULL THEN p.output_hex IS DISTINCT FROM null_tuple
               ELSE right(p.output_hex, 8) IS DISTINCT FROM f.expected
          END;

    IF mismatches IS NOT NULL THEN
        RAISE EXCEPTION 'BINARY real conversion changed: %', mismatches;
    END IF;
END
$$;
