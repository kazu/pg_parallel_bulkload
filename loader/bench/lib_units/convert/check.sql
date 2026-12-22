DO $$
DECLARE
    actual text;
    outcome text;
BEGIN
    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_former_value(
          'lib_units_convert.int4_target'::regclass, '42', -1, 1);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM '42' THEN
        RAISE EXCEPTION 'integer conversion differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_former_value(
          'lib_units_convert.numeric_target'::regclass, '12.3', -1, 1);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM ('12.3'::numeric(6, 2))::text THEN
        RAISE EXCEPTION 'numeric typmod differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_former_value(
          'lib_units_convert.int4_target'::regclass, 'not-an-int', -1, 1);
    IF outcome IS DISTINCT FROM 'error' OR left(actual, 5) IS DISTINCT FROM '22P02' THEN
        RAISE EXCEPTION 'integer input error differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_constraints(
          'lib_units_convert.notnull_target'::regclass, NULL, false, 1);
    IF outcome IS DISTINCT FROM 'error' OR left(actual, 8) IS DISTINCT FROM '1:23502:' THEN
        RAISE EXCEPTION 'NOT NULL check differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_constraints(
          'lib_units_convert.check_target'::regclass, -1, true, 1);
    IF outcome IS DISTINCT FROM 'error' OR left(actual, 8) IS DISTINCT FROM '0:23514:' THEN
        RAISE EXCEPTION 'CHECK check differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_filter_tuple(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.add_one(integer)', 1, 1);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM '-1:2' THEN
        RAISE EXCEPTION 'SQL FILTER differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_filter_tuple(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.add_default(integer,integer)', 2, 1);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM '-1:7' THEN
        RAISE EXCEPTION 'FILTER DEFAULT differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_filter_tuple(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.division(integer)', 0, 1);
    IF outcome IS DISTINCT FROM 'error' OR left(actual, 8) IS DISTINCT FROM '0:22012:' THEN
        RAISE EXCEPTION 'FILTER error differs: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_tupledesc_match(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.notnull_target'::regclass);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM 'true' THEN
        RAISE EXCEPTION 'matching tuple descriptors differ: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_tupledesc_match(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.text_target'::regclass);
    IF outcome IS DISTINCT FROM 'ok' OR actual IS DISTINCT FROM 'false' THEN
        RAISE EXCEPTION 'different tuple descriptors differ: %, %', outcome, actual;
    END IF;

    SELECT convert_from(decode(output_hex, 'hex'), 'UTF8'), status
      INTO STRICT actual, outcome
      FROM lib_units_convert.probe_tupledesc_match(
          'lib_units_convert.int4_target'::regclass,
          'lib_units_convert.two_target'::regclass);
    IF outcome IS DISTINCT FROM 'error' OR left(actual, 6) IS DISTINCT FROM '42804:' THEN
        RAISE EXCEPTION 'descriptor length error differs: %, %', outcome, actual;
    END IF;
END $$;
