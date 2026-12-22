COPY (SELECT fixture, 'binary_record' AS stage, :'variant' AS variant,
             :rep::integer AS rep, result.seconds, result.cpu_seconds,
             result.status, result.output_hex
      FROM (VALUES
          ('char_trim', 'ppbl_probe_record_text', 'CHAR(4)', '41422020', 10000000),
          ('char_nul', 'ppbl_probe_record_text', 'CHAR(4)', '41420043', 10000000),
          ('char_offset', 'ppbl_probe_record_text', 'CHAR(3+4)', '585841422020', 10000000),
          ('varchar', 'ppbl_probe_record_text', 'VARCHAR(4)', '41424344', 10000000),
          ('nullif', 'ppbl_probe_record_text', 'CHAR(4) NULLIF ''NULL''', '4e554c4c', 10000000),
          ('int4', 'ppbl_probe_record_int', 'INTEGER', '2a000000', 10000000),
          ('negative', 'ppbl_probe_record_int', 'INTEGER', 'ffffffff', 10000000),
          ('int_nullif', 'ppbl_probe_record_int', 'INTEGER NULLIF FFFFFFFF', 'ffffffff', 10000000),
          ('uint4', 'ppbl_probe_record_bigint', 'UNSIGNED INTEGER', 'ffffffff', 10000000),
          ('float4', 'ppbl_probe_record_float', 'FLOAT', '0000803f', 10000000),
          ('int_numeric', 'ppbl_probe_record_numeric', 'INTEGER', '2a000000', 1000000),
          ('float_numeric', 'ppbl_probe_record_numeric', 'FLOAT', '0000803f', 1000000)
      ) AS fixture(fixture, relation_name, col, record_hex, iterations)
      CROSS JOIN LATERAL ppbl_probe_binary_record(
          fixture.relation_name::regclass::oid::integer,
          fixture.col, fixture.record_hex, fixture.iterations
      ) AS result) TO STDOUT WITH CSV;
