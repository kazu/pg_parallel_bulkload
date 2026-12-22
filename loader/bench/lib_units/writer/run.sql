\set ON_ERROR_STOP on
COPY (
    SELECT 'buffered_append'::text AS fixture,
           p.stage,
           :'variant'::text AS variant,
           :rep::integer AS rep,
           p.seconds,
           p.cgroup_cpu_seconds AS cpu_seconds,
           'ok'::text AS status,
           encode(convert_to(
               p.num_dup_new::text || ':' || p.num_dup_old::text,
               'UTF8'
           ), 'hex') AS output_hex,
           p.backend_cpu_seconds
      FROM probe_buffered_writer(
          'writer_probe.source'::regclass,
          'writer_probe.target'
      ) AS p
) TO STDOUT WITH (FORMAT csv);
