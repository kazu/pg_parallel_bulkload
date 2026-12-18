\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pageinspect;
DO $$ DECLARE remaining bigint; BEGIN
    SELECT count(*) INTO remaining
    FROM generate_series((SELECT first_block FROM parity.recovery_metadata),
                         (pg_relation_size('parity.actual') / current_setting('block_size')::int)::int - 1) AS block
    CROSS JOIN LATERAL heap_page_items(get_raw_page('parity.actual', block))
    WHERE (page_header(get_raw_page('parity.actual', block))).lsn = '0/0'::pg_lsn
      AND lp_flags <> 0;
    IF remaining <> 0 THEN
        RAISE EXCEPTION 'recovery left % tuple slots in appended pages', remaining;
    END IF;
END $$;
