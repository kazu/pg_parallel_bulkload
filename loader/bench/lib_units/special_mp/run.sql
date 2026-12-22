\set ON_ERROR_STOP on
\ir ../special/multi_process.sql
\ir ../special/binary_multi_process.sql
\ir ../special/binary_multi_process_one_row.sql
COPY (
    SELECT fixture, 'special_mp'::text AS stage,
           :'variant'::text AS variant, :rep::integer AS rep,
           seconds, cpu_seconds, status, output_hex
    FROM special_probe.mp_results
    ORDER BY fixture
) TO STDOUT WITH (FORMAT csv);
