CREATE OR REPLACE FUNCTION public.bench_input_path(
    path text, workers integer, affinity boolean, verify boolean
) RETURNS TABLE (
    stage text, seconds double precision, cpu_seconds double precision,
    cpu_percent double precision, records bigint, fields bigint,
    bytes bigint, frames bigint, digest text
) AS '$libdir/ppbl', 'bench_input_path'
LANGUAGE C STRICT VOLATILE;
