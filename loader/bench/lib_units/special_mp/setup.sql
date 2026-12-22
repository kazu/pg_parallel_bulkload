\set ON_ERROR_STOP on
\ir ../special/setup.sql
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
DROP TABLE IF EXISTS special_probe.mp_results;
CREATE TABLE special_probe.mp_results (
    fixture text PRIMARY KEY,
    status text NOT NULL,
    output_hex text NOT NULL,
    seconds double precision NOT NULL,
    cpu_seconds double precision NOT NULL
);
