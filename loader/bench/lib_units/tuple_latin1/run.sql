\set ON_ERROR_STOP on
\connect tuple_probe_latin1
COPY (
    SELECT 'latin1_non_utf8'::text AS fixture,
           'tuple_to_cstring'::text AS stage,
           :'variant'::text AS variant,
           :rep::integer AS rep,
           result.seconds,
           result.cpu_seconds,
           result.status,
           result.output_hex
      FROM probe_tuple_to_cstring('source_row'::regclass, 500000) AS result
) TO STDOUT WITH (FORMAT csv);
