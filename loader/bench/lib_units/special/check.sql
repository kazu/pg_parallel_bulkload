\set ON_ERROR_STOP on
DO $$
BEGIN
    IF (SELECT count(*) FROM special_probe.target) <> 100000 THEN
        RAISE EXCEPTION 'FUNCTION load row count mismatch';
    END IF;
    IF (SELECT count(*) FROM special_probe.target WHERE label = 'item-' || id::text) <> 100000 THEN
        RAISE EXCEPTION 'FUNCTION load row content mismatch';
    END IF;
    IF (SELECT (count, parse_errors, duplicate_new, duplicate_old)
        FROM special_probe.function_result) IS DISTINCT FROM ROW(100000::bigint, 0::bigint, 0::bigint, 0::bigint) THEN
        RAISE EXCEPTION 'FUNCTION load counters mismatch';
    END IF;
    IF (SELECT count(*) FROM special_probe.target_args) <> 3 OR
       (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
        FROM special_probe.target_args) IS DISTINCT FROM '201:arg-201,202:arg-202,203:arg-203' THEN
        RAISE EXCEPTION 'FUNCTION arguments mismatch';
    END IF;
    IF (SELECT (count, parse_errors, duplicate_new, duplicate_old)
        FROM special_probe.function_args_result) IS DISTINCT FROM ROW(3::bigint, 0::bigint, 0::bigint, 0::bigint) THEN
        RAISE EXCEPTION 'FUNCTION arguments counters mismatch';
    END IF;
    IF (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
        FROM special_probe.target_default) IS DISTINCT FROM '501:default-501,502:default-502' OR
       (SELECT count FROM special_probe.function_default_result) IS DISTINCT FROM 2 THEN
        RAISE EXCEPTION 'FUNCTION default arguments mismatch';
    END IF;
    IF (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
        FROM special_probe.target_variadic) IS DISTINCT FROM
       '701:variadic-701,702:variadic-702,703:variadic-703' OR
       (SELECT count FROM special_probe.function_variadic_result) IS DISTINCT FROM 3 THEN
        RAISE EXCEPTION 'FUNCTION variadic arguments mismatch';
    END IF;
    IF (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
        FROM special_probe.target_null) IS DISTINCT FROM '801:null' OR
       (SELECT count FROM special_probe.function_null_result) IS DISTINCT FROM 1 THEN
        RAISE EXCEPTION 'FUNCTION NULL argument mismatch';
    END IF;
    IF (SELECT count(*) FROM special_probe.target_direct) <> 100000 OR
       (SELECT count(*) FROM special_probe.target_direct
        WHERE label = 'direct-' || id::text) <> 100000 OR
       (SELECT count FROM special_probe.function_direct_result) IS DISTINCT FROM 100000 THEN
        RAISE EXCEPTION 'FUNCTION DIRECT mismatch';
    END IF;
    IF (SELECT count(*) FROM special_probe.target_direct
        WHERE id IN (1, 50000, 100000)) <> 3 OR
       (SELECT indisvalid FROM pg_index
            WHERE indexrelid = 'special_probe.target_direct_id_idx'::regclass) IS DISTINCT FROM true OR
       pg_relation_size('special_probe.target_direct') = 0 OR
       pg_relation_size('special_probe.target_direct_id_idx') = 0 THEN
        RAISE EXCEPTION 'FUNCTION DIRECT index mismatch';
    END IF;
    IF pg_relation_size('special_probe.target_direct'::regclass) IS DISTINCT FROM
       (SELECT (max(split_part(btrim(ctid::text, '()'), ',', 1)::bigint) + 1) *
               current_setting('block_size')::bigint
        FROM special_probe.target_direct) THEN
        RAISE EXCEPTION 'FUNCTION DIRECT trailing heap pages';
    END IF;
    IF (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
        (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
        'special_probe.target_direct'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'FUNCTION DIRECT loadstatus file remained';
    END IF;
    IF (SELECT count FROM special_probe.function_toast_result) IS DISTINCT FROM 1 OR
       (SELECT count(*) FROM special_probe.target_toast WHERE id = 1 AND
        octet_length(label) = 16384 AND
        label = (SELECT label FROM special_probe.rows_toast())) <> 1 OR
       pg_relation_size('special_probe.target_toast_id_idx') = 0 OR
       (SELECT pg_relation_size(reltoastrelid) FROM pg_class
        WHERE oid = 'special_probe.target_toast'::regclass) = 0 THEN
        RAISE EXCEPTION 'FUNCTION DIRECT TOAST mismatch';
    END IF;
    IF pg_relation_size('special_probe.target_toast'::regclass) IS DISTINCT FROM
       (SELECT (max(split_part(btrim(ctid::text, '()'), ',', 1)::bigint) + 1) *
               current_setting('block_size')::bigint
        FROM special_probe.target_toast) THEN
        RAISE EXCEPTION 'FUNCTION DIRECT TOAST trailing heap pages';
    END IF;
    IF (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
        (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
        'special_probe.target_toast'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'FUNCTION DIRECT TOAST loadstatus file remained';
    END IF;
    IF (SELECT count FROM special_probe.function_empty_result) IS DISTINCT FROM 0 OR
       (SELECT count(*) FROM special_probe.target_empty) <> 0 OR
       pg_relation_size('special_probe.target_empty'::regclass) <> 0 THEN
        RAISE EXCEPTION 'FUNCTION DIRECT empty input mismatch';
    END IF;
    IF (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
        (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
        'special_probe.target_empty'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'FUNCTION DIRECT empty loadstatus file remained';
    END IF;
    IF (SELECT count(*) FROM special_probe.error_result
        WHERE sqlstate = '22012' AND message = 'division by zero') <> 1 OR
       (SELECT count(*) FROM special_probe.target_error) <> 0 THEN
        RAISE EXCEPTION 'FUNCTION DIRECT error mismatch';
    END IF;
    IF (pg_stat_file(current_setting('data_directory') || '/pg_bulkload/' ||
        (SELECT oid::text FROM pg_database WHERE datname = current_database()) || '.' ||
        'special_probe.target_error'::regclass::oid::text || '.loadstatus', true)).size IS NOT NULL THEN
        RAISE EXCEPTION 'FUNCTION DIRECT error loadstatus file remained';
    END IF;
    IF (SELECT (count, parse_errors, duplicate_new, duplicate_old)
        FROM special_probe.function_binary_result) IS DISTINCT FROM ROW(3::bigint, 0::bigint, 0::bigint, 0::bigint) OR
       octet_length(pg_read_binary_file('/tmp/ppbl-unit-special/function.bin')) <> 60 THEN
        RAISE EXCEPTION 'FUNCTION BINARY mismatch';
    END IF;
    IF (SELECT (count, parse_errors, duplicate_new, duplicate_old)
        FROM special_probe.binary_result) IS DISTINCT FROM ROW(100000::bigint, 0::bigint, 0::bigint, 0::bigint) THEN
        RAISE EXCEPTION 'BINARY writer counters mismatch';
    END IF;
    IF (SELECT (count, parse_errors) FROM special_probe.function_reload_result) IS DISTINCT FROM
       ROW(3::bigint, 0::bigint) OR
       (SELECT string_agg(id::text || ':' || label, ',' ORDER BY id)
        FROM special_probe.target_function_reload) IS DISTINCT FROM
       '901:bin-901,902:bin-902,903:bin-903' THEN
        RAISE EXCEPTION 'FUNCTION BINARY reread mismatch';
    END IF;
    IF (SELECT (count, parse_errors) FROM special_probe.binary_reload_result) IS DISTINCT FROM
       ROW(100000::bigint, 0::bigint) OR
       (SELECT count(*) FROM special_probe.target_binary_reload) <> 100000 OR
       (SELECT count(*) FROM special_probe.target_binary_reload
        WHERE label = 'item-' || id::text) <> 100000 THEN
        RAISE EXCEPTION 'CSV BINARY reread mismatch';
    END IF;
END $$;
