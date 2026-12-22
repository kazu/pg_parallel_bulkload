-- psql -q -t -A -v variant=lib|rust -v rep=1..3
COPY (
    WITH cases(fixture, signature) AS (
        VALUES
            ('unique_without_args', 'lib_units_filter_args.unique_filter'),
            ('overloaded_without_args', 'lib_units_filter_args.overloaded'),
            ('overloaded_with_args', 'lib_units_filter_args.overloaded(integer)')
    )
    SELECT c.fixture, 'filter_init_args', :'variant', :rep,
           p.seconds, p.cpu_seconds, p.status, p.output_hex
    FROM cases AS c
    CROSS JOIN LATERAL lib_units_filter_args.probe_filter_init(
        'lib_units_filter_args.target'::regclass, c.signature) AS p
    ORDER BY c.fixture
) TO STDOUT WITH CSV;
