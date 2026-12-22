COPY (SELECT fixture, 'reader_settings' AS stage, :'variant' AS variant,
             :rep::integer AS rep, result.seconds, result.cpu_seconds,
             result.status,
             encode(convert_to(result.output_hex, 'UTF8'), 'hex') AS output_hex
      FROM (VALUES
          ('csv_default', 'CSV', E'INPUT=/dev/null'),
          ('csv_limit', 'CSV', E'INPUT=/dev/null\nLIMIT=42'),
          ('csv_errors', 'CSV', E'INPUT=/dev/null\nPARSE_ERRORS=7'),
          ('csv_paths', 'CSV', E'INPUT=/dev/null\nLOGFILE=/tmp/reader.log\nPARSE_BADFILE=/tmp/reader.prs'),
          ('csv_flags', 'CSV', E'INPUT=/dev/null\nCHECK_CONSTRAINTS=YES'),
          ('csv_infinite', 'CSV', E'INPUT=/dev/null\nLIMIT=INFINITE\nPARSE_ERRORS=INFINITE'),
          ('csv_encoding', 'CSV', E'INPUT=/dev/null\nENCODING=UTF8'),
          ('binary', 'BINARY', E'INPUT=/dev/null\nCOL=CHAR(4)\nSTRIDE=5')
      ) AS fixture(fixture, type_name, params)
      CROSS JOIN LATERAL ppbl_probe_reader_settings(
          fixture.type_name, fixture.params, 200000
      ) AS result) TO STDOUT WITH CSV;
