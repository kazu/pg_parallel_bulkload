\set ON_ERROR_STOP on
SELECT bt_index_check('pg19_regression.direct_pkey'::regclass);
SELECT bt_index_check('pg19_regression.direct_parallel_pkey'::regclass);
SELECT bt_index_check('pg19_regression.buffered_pkey'::regclass);
DO $$
BEGIN
    IF (SELECT count(*) FROM pg19_regression.direct) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.direct
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) OR
        (SELECT count(DISTINCT worker_pid) FROM pg19_regression.direct) <> 4 THEN
        RAISE EXCEPTION 'DIRECT rows differ after restart';
    END IF;
    IF (SELECT count(*) FROM pg19_regression.buffered) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.buffered
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) THEN
        RAISE EXCEPTION 'BUFFERED rows differ after restart';
    END IF;
    IF (SELECT count(*) FROM pg19_regression.direct_parallel) <> 256 OR
        EXISTS (SELECT FROM pg19_regression.direct_parallel
                WHERE id NOT BETWEEN 1 AND 256 OR label <> 'label-' || id) THEN
        RAISE EXCEPTION 'parallel DIRECT rows differ after restart';
    END IF;
    IF (SELECT count(*) FROM function_toast_contract.output) <> 1 THEN
        RAISE EXCEPTION 'FUNCTION rows differ after restart';
    END IF;
END;
$$;
