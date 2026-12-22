COPY (
    SELECT fixture, stage, :'variant' AS variant, :rep::integer AS rep,
           result.seconds, result.cpu_seconds, result.status, result.output_hex
    FROM (VALUES
        ('bytes_1', 1), ('bytes_3', 3), ('bytes_16', 16)
    ) AS sizes(fixture, read_size)
    CROSS JOIN (VALUES ('create'), ('read'), ('close')) AS stages(stage)
    CROSS JOIN LATERAL ppbl_probe_file_source(
        'unit_source.fixture'::regclass::integer,
        '/tmp/ppbl-unit-source.csv', sizes.read_size, 50000, stages.stage
    ) AS result
) TO STDOUT WITH CSV;
