-- parity/crash-prepare.sql plus a PARALLEL SAFE pause: in ppbl a SAFE FILTER
-- runs in the load workers, so the worker that holds the first row is the one
-- sleeping, and the crash matrix can find and stop the process that writes.
\i /parity/crash-prepare.sql
CREATE OR REPLACE FUNCTION parity.pause_first_safe(bigint, text, integer)
RETURNS parity.actual LANGUAGE plpgsql PARALLEL SAFE AS $$
BEGIN
    IF $1 = 1 THEN
        WHILE (pg_stat_file('/parity-data/fault.go', true)).size IS NULL LOOP
            PERFORM pg_sleep(0.01);
        END LOOP;
    END IF;
    RETURN ROW($1, $2, $3)::parity.actual;
END
$$;
