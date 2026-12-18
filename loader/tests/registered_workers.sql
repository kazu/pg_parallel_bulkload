-- More processes than max_worker_processes lets the load register: it runs
-- with the ones it registers, the same rows as COPY and valid indexes, for
-- the loading workers by DIRECT, for merge-only processes past two loading
-- workers, both with the ranges sampled before the workers start
-- (SAMPLE_FRACTION: the merge's process count set after `launch`) and from
-- their first frames, and by BUFFERED.  Included by direct.sql
-- (direct.reference, :path).
SELECT set_config('direct.registered_path', :'path', false) AS registered_path \gset
CREATE TABLE direct.registered (LIKE direct.sample);
CREATE INDEX registered_id ON direct.registered (id);
CREATE INDEX registered_time ON direct.registered (observed_at);
DO $$
DECLARE
    over text := (current_setting('max_worker_processes')::int + 8)::text;
    spec text;
    opts text[];
BEGIN
    FOREACH spec IN ARRAY ARRAY[
        'PARALLEL_WORKERS=%s,WRITER=DIRECT',
        'PARALLEL_WORKERS=2,MERGE_WORKERS=%s',
        'PARALLEL_WORKERS=%s,WRITER=DIRECT,SAMPLE_FRACTION=0.1',
        'PARALLEL_WORKERS=2,MERGE_WORKERS=%s,SAMPLE_FRACTION=0.1',
        'PARALLEL_WORKERS=%s,WRITER=BUFFERED'] LOOP
        opts := string_to_array(format(spec, over), ',');
        TRUNCATE direct.registered;
        PERFORM ppbl.load(ARRAY['INPUT=' || current_setting('direct.registered_path'),
                                'OUTPUT=direct.registered', 'TYPE=CSV'] || opts);
        IF EXISTS (SELECT * FROM direct.registered EXCEPT ALL SELECT * FROM direct.reference)
           OR EXISTS (SELECT * FROM direct.reference EXCEPT ALL SELECT * FROM direct.registered) THEN
            RAISE EXCEPTION 'registered workers: % loaded other rows than COPY', opts;
        END IF;
        PERFORM bt_index_parent_check('direct.registered_id'::regclass, heapallindexed => true, rootdescend => true);
        PERFORM bt_index_parent_check('direct.registered_time'::regclass, heapallindexed => true, rootdescend => true);
        RAISE NOTICE 'registered workers: % loaded the rows of COPY, indexes checked', opts;
    END LOOP;
END $$;
