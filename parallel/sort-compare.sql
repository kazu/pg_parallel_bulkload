\set ON_ERROR_STOP on
-- one table per shape, direction, NULLs (every 17th row) and value spread
-- (random or 32 values), 149,797 rows each (the largest sort buffer
-- measured), its one index without posting lists
CREATE SCHEMA sort_compare;
CREATE TABLE sort_compare.shapes (shape text, cols text, asc_key text, desc_key text, spread text[], few text[]);
INSERT INTO sort_compare.shapes VALUES
    ('int4', 'v int4', 'v', 'v DESC NULLS FIRST',
     '{"floor((random() - 0.5) * 4294967294)::int4"}', '{"(i % 32 - 16)::int4"}'),
    ('int8', 'v int8', 'v', 'v DESC NULLS FIRST',
     '{"floor((random() - 0.5) * 1.8e19)::numeric::int8"}', '{"(i % 32 - 16)::int8"}'),
    ('timestamp', 'v timestamp', 'v', 'v DESC NULLS FIRST',
     '{"timestamp ''2026-01-01'' + (random() - 0.5) * interval ''100 years''"}',
     '{"timestamp ''2026-01-01'' + (i % 32) * interval ''1 day''"}'),
    ('text_c', 'v text COLLATE "C"', 'v', 'v DESC NULLS FIRST',
     '{"substr(md5(random()::text), 1, 8 + (i % 9)::int)"}', '{"''value-'' || (i % 32)"}'),
    ('int4_timestamp', 'v int4, w timestamp', 'v, w', 'v DESC NULLS FIRST, w DESC NULLS FIRST',
     '{"floor((random() - 0.5) * 4294967294)::int4","timestamp ''2026-01-01'' + (random() - 0.5) * interval ''100 years''"}',
     '{"(i % 32 - 16)::int4","timestamp ''2026-01-01'' + (random() - 0.5) * interval ''100 years''"}');
SELECT setseed(0.42) \gset
DO $$
DECLARE
    s record;
    d text;
    z bool;
    f bool;
    t text;
BEGIN
    FOR s IN SELECT * FROM sort_compare.shapes ORDER BY shape LOOP
        FOREACH d IN ARRAY ARRAY['asc', 'desc'] LOOP
            FOREACH z IN ARRAY ARRAY[false, true] LOOP
                FOREACH f IN ARRAY ARRAY[false, true] LOOP
                    t := format('sort_compare.%s_%s_%s_%s', s.shape, d, CASE WHEN z THEN 'nulls' ELSE 'nonull' END,
                                CASE WHEN f THEN 'few' ELSE 'spread' END);
                    EXECUTE format('CREATE TABLE %s (%s)', t, s.cols);
                    EXECUTE format('INSERT INTO %s SELECT %s FROM generate_series(1, 149797) i', t,
                                   (SELECT string_agg(format('CASE WHEN %L AND i %% 17 = 0 THEN NULL ELSE %s END', z, e),
                                                      ', ' ORDER BY k)
                                    FROM unnest(CASE WHEN f THEN s.few ELSE s.spread END) WITH ORDINALITY u(e, k)));
                    EXECUTE format('CREATE INDEX ON %s (%s) WITH (deduplicate_items = off)', t,
                                   CASE WHEN d = 'asc' THEN s.asc_key ELSE s.desc_key END);
                END LOOP;
            END LOOP;
        END LOOP;
    END LOOP;
END $$;
CHECKPOINT;
CREATE FUNCTION sort_compare.run(regclass, integer, integer, integer)
RETURNS TABLE(rep integer, pg_seconds double precision, rust_seconds double precision, encode_seconds double precision,
              pg_cores double precision, rust_cores double precision, equal boolean)
AS '$libdir/ppbl_sort_compare', 'probe_sort_compare' LANGUAGE C STRICT;
\copy (SELECT s.shape, d.direction, n.entries, p.pattern, z.nulls, r.* FROM sort_compare.shapes s CROSS JOIN (VALUES ('asc'), ('desc')) AS d(direction) CROSS JOIN (VALUES (87382), (131072), (149797)) AS n(entries) CROSS JOIN generate_series(0, 3) AS p(pattern) CROSS JOIN (VALUES (false), (true)) AS z(nulls) CROSS JOIN LATERAL sort_compare.run(format('sort_compare.%s_%s_%s_%s', s.shape, d.direction, CASE WHEN z.nulls THEN 'nulls' ELSE 'nonull' END, CASE WHEN p.pattern = 3 THEN 'few' ELSE 'spread' END)::regclass, n.entries, CASE WHEN p.pattern = 3 THEN 0 ELSE p.pattern END, 6) r) TO STDOUT WITH CSV HEADER
