\set ON_ERROR_STOP on
COPY (
    SELECT cases.fixture,
           'tuple_to_cstring'::text AS stage,
           :'variant'::text AS variant,
           :rep::integer AS rep,
           result.seconds,
           result.cpu_seconds,
           result.status,
           result.output_hex
      FROM (VALUES
          ('ordinary', 'tuple_probe.ordinary'::regclass),
          ('empty', 'tuple_probe.empty_value'::regclass),
          ('null', 'tuple_probe.null_value'::regclass),
          ('special', 'tuple_probe.special'::regclass),
          ('dropped', 'tuple_probe.dropped'::regclass)
      ) AS cases(fixture, source)
      CROSS JOIN LATERAL probe_tuple_to_cstring(cases.source, 1000000) AS result
) TO STDOUT WITH (FORMAT csv);
