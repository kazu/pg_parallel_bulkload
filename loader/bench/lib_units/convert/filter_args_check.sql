DO $$
BEGIN
    IF (SELECT status FROM lib_units_filter_args.probe_filter_init(
            'lib_units_filter_args.target'::regclass,
            'lib_units_filter_args.unique_filter')) IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'unique FILTER name without arguments must resolve';
    END IF;
    IF (SELECT status FROM lib_units_filter_args.probe_filter_init(
            'lib_units_filter_args.target'::regclass,
            'lib_units_filter_args.overloaded')) IS DISTINCT FROM 'error' THEN
        RAISE EXCEPTION 'overloaded FILTER name without arguments must be ambiguous';
    END IF;
    IF (SELECT status FROM lib_units_filter_args.probe_filter_init(
            'lib_units_filter_args.target'::regclass,
            'lib_units_filter_args.overloaded(integer)')) IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'explicit FILTER argument type must select one overload';
    END IF;
END $$;
