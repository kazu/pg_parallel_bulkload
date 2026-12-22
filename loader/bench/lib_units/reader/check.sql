DO $$
BEGIN
    IF (SELECT output_hex FROM ppbl_probe_binary_col('INTEGER', false, 1))
       IS DISTINCT FROM '0,4,23,0,0:' THEN
        RAISE EXCEPTION 'INTEGER COL metadata differs from PostgreSQL int4';
    END IF;
    IF (SELECT status FROM ppbl_probe_binary_col('CHAR(4)', false, 1))
       IS DISTINCT FROM 'ok' THEN
        RAISE EXCEPTION 'CHAR COL metadata probe failed';
    END IF;
END
$$;
