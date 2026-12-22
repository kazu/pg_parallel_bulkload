\set ON_ERROR_STOP on
-- Run separately from the timed queue fixture, after queue/setup.sql.
DROP SCHEMA IF EXISTS "Queue Case" CASCADE;
CREATE SCHEMA "Queue Case";
DROP TABLE IF EXISTS public."MiX""ed";
CREATE TABLE "Queue Case".source (id integer, label text, bucket integer);
CREATE TABLE "Queue Case"."MiX""ed" (LIKE "Queue Case".source);
CREATE TABLE public."MiX""ed" (LIKE "Queue Case".source);
INSERT INTO "Queue Case".source VALUES (1, 'one', 1), (2, 'two', 2);
CREATE UNIQUE INDEX ON "Queue Case"."MiX""ed" (id);
SET search_path = public;
SELECT count(*) FROM probe_parallel_buffered_writer(
    '"Queue Case".source'::regclass, '"Queue Case"."MiX""ed"'
);
DO $$
BEGIN
    IF (SELECT count(*) FROM "Queue Case"."MiX""ed") <> 2
       OR (SELECT count(*) FROM public."MiX""ed") <> 0
       OR EXISTS (
           SELECT * FROM "Queue Case".source
           EXCEPT ALL SELECT * FROM "Queue Case"."MiX""ed"
       ) THEN
        RAISE EXCEPTION 'parallel writer chose the wrong schema or changed rows';
    END IF;
END
$$;
