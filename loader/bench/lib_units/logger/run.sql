\set ON_ERROR_STOP on
COPY (
    SELECT fixture.name AS fixture, 'logger_log' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           result.seconds, result.cpu_seconds, result.status, result.output_hex
    FROM (VALUES
        ('info', false, false, 17, 'loaded 2 rows ', 1000),
        ('verbose_warning', true, false, 19, 'rejected one row ', 1000),
        ('quiet_warning', false, false, 19, 'rejected one row ', 1000),
        ('writer_info', true, true, 17, 'writer info ', 2000000),
        ('writer_warning', true, true, 19, 'writer warning ', 1000)
    ) AS fixture(name, verbose_flag, writer, elevel, message, iterations)
    CROSS JOIN LATERAL ppbl_probe_logger(
        format('/tmp/ppbl-unit-logger-%s-%s-%s-%s-%s.log',
               pg_backend_pid(), txid_current(), :'variant', :rep, fixture.name),
        fixture.verbose_flag, fixture.writer, fixture.elevel, fixture.message,
        fixture.iterations
    ) AS result
) TO STDOUT WITH CSV;

COPY (
    SELECT fixture.name AS fixture, 'validate_lsf_directory' AS stage,
           :'variant' AS variant, :rep::integer AS rep,
           result.seconds, result.cpu_seconds, result.status, result.output_hex
    FROM (VALUES
        ('missing', false),
        ('existing', true)
    ) AS fixture(name, exists)
    CROSS JOIN LATERAL ppbl_probe_lsf_directory(
        format('/tmp/ppbl-unit-lsf-%s-%s-%s-%s-%s',
               pg_backend_pid(), txid_current(), :'variant', :rep, fixture.name),
        fixture.exists
    ) AS result
) TO STDOUT WITH CSV;
