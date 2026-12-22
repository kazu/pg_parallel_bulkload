\set ON_ERROR_STOP on
DO $$
DECLARE
    expected text[] := ARRAY[
        'binary_multi_empty', 'binary_multi_missing_out_col',
        'binary_multi_one_row', 'function_multi', 'function_multi_empty',
        'function_multi_source_error', 'tuple_invalid_input'
    ];
BEGIN
    IF (SELECT count(*) FROM special_probe.mp_results) <> 7
       OR (SELECT array_agg(fixture ORDER BY fixture)
           FROM special_probe.mp_results)
          IS DISTINCT FROM (SELECT array_agg(name ORDER BY name)
              FROM unnest(expected) AS names(name))
       OR EXISTS (
           SELECT 1 FROM special_probe.mp_results
           WHERE status IS NULL OR status NOT IN ('ok', 'error')
              OR seconds IS NULL OR seconds <= 0
              OR cpu_seconds IS NULL OR cpu_seconds < 0
              OR output_hex IS NULL OR output_hex !~ '^([0-9a-f]{2})+$'
       ) THEN
        RAISE EXCEPTION 'MULTI_PROCESS result rows differ';
    END IF;
END;
$$;
