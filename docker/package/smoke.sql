CREATE EXTENSION ppbl CASCADE;
CREATE TABLE ppbl_package_smoke (id bigint PRIMARY KEY, label text NOT NULL);
SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-package-smoke.csv.seek.zst',
    'OUTPUT=ppbl_package_smoke',
    'TYPE=CSV',
    'WRITER=DIRECT',
    'PARALLEL_WORKERS=4'
]);
DO $$
BEGIN
    IF (SELECT array_agg(label ORDER BY id) FROM ppbl_package_smoke)
        IS DISTINCT FROM ARRAY['alpha', 'beta'] THEN
        RAISE EXCEPTION 'the packaged loader did not load both rows';
    END IF;
END;
$$;
