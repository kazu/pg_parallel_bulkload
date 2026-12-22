\set ON_ERROR_STOP on
DO $check$
BEGIN
    IF (SELECT count(*) FROM writer_probe.source) <> 4000
       OR (SELECT count(*) FROM writer_probe.target) <> 4200
       OR EXISTS (
        SELECT * FROM writer_probe.target EXCEPT ALL SELECT * FROM writer_probe.expected
    ) OR EXISTS (
        SELECT * FROM writer_probe.expected EXCEPT ALL SELECT * FROM writer_probe.target
    ) OR EXISTS (
        SELECT * FROM verify_heapam('writer_probe.target')
    ) OR EXISTS (
        SELECT 1 FROM pg_index WHERE indrelid = 'writer_probe.target'::regclass
    ) THEN
        RAISE EXCEPTION 'writer no-index mismatch';
    END IF;
END
$check$;
