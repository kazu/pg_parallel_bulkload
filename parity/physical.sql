\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS amcheck;
CREATE TEMP TABLE check_target AS SELECT :'target'::regclass AS relation;
DO $$
DECLARE
    target regclass := (SELECT relation FROM check_target);
    idx regclass;
    errors text[] := '{}';
BEGIN
    BEGIN
        PERFORM * FROM verify_heapam(target, on_error_stop => true);
    EXCEPTION WHEN OTHERS THEN
        errors := array_append(errors, target::text || ': ' || SQLERRM);
    END;
    FOR idx IN SELECT indexrelid::regclass FROM pg_index
        JOIN pg_class ON oid=indexrelid JOIN pg_am ON pg_am.oid=relam
        WHERE indrelid=target AND amname='btree'
    LOOP
        BEGIN
            PERFORM bt_index_parent_check(idx, heapallindexed => true, rootdescend => true);
        EXCEPTION WHEN OTHERS THEN
            errors := array_append(errors, idx::text || ': ' || SQLERRM);
        END;
    END LOOP;
    IF cardinality(errors) > 0 THEN
        RAISE EXCEPTION 'physical integrity: %', array_to_string(errors, '; ');
    END IF;
END $$;
