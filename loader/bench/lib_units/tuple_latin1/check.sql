\set ON_ERROR_STOP on
\connect tuple_probe_latin1
DO $$
DECLARE
    source_bytes text;
    formatted_bytes text;
BEGIN
    SELECT encode(convert_to(value, 'LATIN1'), 'hex')
      INTO STRICT source_bytes FROM source_row;
    SELECT output_hex INTO STRICT formatted_bytes
      FROM probe_tuple_to_cstring('source_row'::regclass, 1);
    IF source_bytes IS DISTINCT FROM 'e9' OR formatted_bytes IS DISTINCT FROM 'efbfbd' THEN
        RAISE EXCEPTION 'LATIN1 formatter differs: input %, output %',
            source_bytes, formatted_bytes;
    END IF;
END;
$$;
