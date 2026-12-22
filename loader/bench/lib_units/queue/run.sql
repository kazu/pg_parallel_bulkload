\set ON_ERROR_STOP on
COPY (
    SELECT 'parallel_buffered_300k'::text AS fixture,
           p.stage, :'variant'::text AS variant, :rep::integer AS rep,
           p.seconds, p.cpu_seconds, 'ok'::text AS status,
           encode(convert_to(
               p.num_dup_new::text || ':' || p.num_dup_old::text,
               'UTF8'
           ), 'hex') AS output_hex,
           p.backend_cpu_seconds
    FROM probe_parallel_buffered_writer(
        'queue_probe.source'::regclass, 'queue_probe.target'
    ) AS p
) TO STDOUT WITH (FORMAT csv);
