\set ON_ERROR_STOP on
TRUNCATE special_probe.target;
CREATE TABLE special_probe.mp_function_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.rows()', 'OUTPUT=special_probe.target',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'MULTI_PROCESS=YES'
]);
INSERT INTO special_probe.mp_results
SELECT 'function_multi', 'ok',
       encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                   r.duplicate_new, r.duplicate_old,
                   (SELECT md5(string_agg(id::text || ':' || label, ',' ORDER BY id))
                    FROM special_probe.target)), 'UTF8'), 'hex'),
       GREATEST(r.duration, 1e-9), r.system_time + r.user_time
FROM special_probe.mp_function_result AS r;
DO $$
BEGIN
    IF (SELECT count(*) FROM special_probe.target) <> 100000 OR
       (SELECT min(id) FROM special_probe.target) <> 1 OR
       (SELECT max(id) FROM special_probe.target) <> 100000 OR
       (SELECT count(*) FROM special_probe.target
        WHERE label = 'item-' || id::text) <> 100000 THEN
        RAISE EXCEPTION 'MULTI_PROCESS lost source rows';
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION special_probe.empty_rows()
RETURNS SETOF special_probe.target LANGUAGE SQL AS $$
    SELECT id, 'item-' || id::text FROM generate_series(1, 0) AS id
$$;
TRUNCATE special_probe.target;
CREATE TABLE special_probe.mp_empty_result AS
SELECT * FROM ppbl.load(ARRAY[
    'INPUT=special_probe.empty_rows()', 'OUTPUT=special_probe.target',
    'TYPE=FUNCTION', 'WRITER=BUFFERED', 'MULTI_PROCESS=YES'
]);
INSERT INTO special_probe.mp_results
SELECT 'function_multi_empty', 'ok',
       encode(convert_to(concat_ws('|', r.skip, r.count, r.parse_errors,
                   r.duplicate_new, r.duplicate_old,
                   (SELECT count(*) FROM special_probe.target)), 'UTF8'), 'hex'),
       GREATEST(r.duration, 1e-9), r.system_time + r.user_time
FROM special_probe.mp_empty_result AS r;
DO $$
BEGIN
    IF (SELECT count(*) FROM special_probe.target) <> 0 THEN
        RAISE EXCEPTION 'empty MULTI_PROCESS input inserted rows';
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION special_probe.failing_rows()
RETURNS SETOF special_probe.target LANGUAGE SQL AS $$
    SELECT CASE WHEN id = 501 THEN id / (id - 501) ELSE id END,
           'item-' || id::text
    FROM generate_series(1, 1000) AS id
$$;
DO $$
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=special_probe.failing_rows()', 'OUTPUT=special_probe.target',
            'TYPE=FUNCTION', 'WRITER=BUFFERED', 'MULTI_PROCESS=YES'
        ]);
        RAISE EXCEPTION 'expected MULTI_PROCESS source failure';
    EXCEPTION WHEN division_by_zero THEN
        INSERT INTO special_probe.mp_results VALUES
            ('function_multi_source_error', 'error',
             encode(convert_to(SQLSTATE || '|' || SQLERRM, 'UTF8'), 'hex'),
             1e-9, 0);
    END;
END
$$;
DO $$
BEGIN
    IF (SELECT count(*) FROM special_probe.target) <> 0 THEN
        RAISE EXCEPTION 'failed MULTI_PROCESS load left rows';
    END IF;
END
$$;

DO $$
BEGIN
    BEGIN
        PERFORM * FROM ppbl.load(ARRAY[
            'INPUT=invalid-key', 'OUTPUT=special_probe.target',
            'TYPE=TUPLE', 'WRITER=BUFFERED'
        ]);
        RAISE EXCEPTION 'expected TYPE=TUPLE input failure';
    EXCEPTION WHEN others THEN
        IF SQLERRM = 'expected TYPE=TUPLE input failure' THEN
            RAISE;
        END IF;
        IF SQLSTATE <> 'XX000' OR SQLERRM <> 'invalid shmem key format: invalid-key' THEN
            RAISE EXCEPTION 'unexpected TYPE=TUPLE error: %, %', SQLSTATE, SQLERRM;
        END IF;
        INSERT INTO special_probe.mp_results VALUES
            ('tuple_invalid_input', 'error',
             encode(convert_to(SQLSTATE || '|' || SQLERRM, 'UTF8'), 'hex'),
             1e-9, 0);
    END;
END
$$;
DO $$
BEGIN
    IF (SELECT count(*) FROM special_probe.target) <> 0 THEN
        RAISE EXCEPTION 'invalid TYPE=TUPLE input left rows';
    END IF;
END
$$;
