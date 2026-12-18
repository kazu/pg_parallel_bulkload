-- INDEX_STATS=YES logs one line naming every one of the table's 40 indexes
-- with what the writers spent on it, by the pool and by the single process;
-- without INDEX_STATS there is no line.  parallel/run.sh counts the lines and
-- their indexes in the log, and adds up their times against the stage line's.
-- The indexes are on observed_at, which the input does not keep in order, so
-- that each one's sort takes long enough to show (an index on id sorts
-- entries already in order).  The rows are those of COPY either way.
-- Included by direct.sql (direct.reference, :path).
SELECT set_config('direct.stats_path', :'path', false) AS stats_path \gset
CREATE TABLE direct.stats (LIKE direct.sample);
DO $$
BEGIN
    FOR i IN 1..40 LOOP
        EXECUTE format('CREATE INDEX stats_%s ON direct.stats (observed_at)', i);
    END LOOP;
END $$;
SET client_min_messages = log;
DO $$
DECLARE
    spec text;
BEGIN
    FOREACH spec IN ARRAY ARRAY[
        'PARALLEL_WORKERS=4,INDEX_STATS=YES',
        'PARALLEL_WORKERS=1,INDEX_STATS=YES',
        'PARALLEL_WORKERS=4'] LOOP
        TRUNCATE direct.stats;
        PERFORM ppbl.load(ARRAY['INPUT=' || current_setting('direct.stats_path'),
                                'OUTPUT=direct.stats', 'TYPE=CSV'] || string_to_array(spec, ','));
        IF EXISTS (SELECT * FROM direct.stats EXCEPT ALL SELECT * FROM direct.reference)
           OR EXISTS (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.stats) THEN
            RAISE EXCEPTION 'index stats: % loaded other rows than COPY', spec;
        END IF;
    END LOOP;
END $$;
RESET client_min_messages;
