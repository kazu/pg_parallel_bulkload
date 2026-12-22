COPY (
    SELECT fixture, stage, :'variant' AS variant, :rep::integer AS rep,
           result.seconds, result.cpu_seconds, result.status, result.output_hex
    FROM (VALUES
        ('multiline', '/tmp/ppbl-unit-csv-multiline.csv', 0::bigint, false, 0::bigint),
        ('quoted_null', '/tmp/ppbl-unit-csv-multiline.csv', 0::bigint, true, 0::bigint),
        ('skip_physical_line', '/tmp/ppbl-unit-csv-skip.csv', 1::bigint, false, 0::bigint),
        ('parse_badfile', '/tmp/ppbl-unit-csv-bad.csv', 0::bigint, false, 1::bigint)
    ) AS fixtures(fixture, path, skipped, forced, errors)
    CROSS JOIN (VALUES ('init'), ('next'), ('close')) AS stages(stage)
    CROSS JOIN LATERAL ppbl_probe_csv_reader(
        'unit_csv.fixture'::regclass::integer,
        fixtures.path, fixtures.skipped, 'NULL',
        fixtures.forced, fixtures.errors, 3000, stages.stage
    ) AS result
) TO STDOUT WITH CSV;
