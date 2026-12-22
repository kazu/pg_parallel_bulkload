\set ON_ERROR_STOP on
COPY (
    SELECT 'buffered_empty_single'::text AS fixture,
           p.stage,
           :'variant'::text AS variant,
           :rep::integer AS rep,
           p.seconds,
           p.cgroup_cpu_seconds AS cpu_seconds,
           'ok'::text AS status,
           encode(convert_to(p.repeats::text, 'UTF8'), 'hex') AS output_hex,
           p.backend_cpu_seconds
      FROM probe_buffered_writer_empty('writer_probe.empty_target', 1) AS p
) TO STDOUT WITH (FORMAT csv);
