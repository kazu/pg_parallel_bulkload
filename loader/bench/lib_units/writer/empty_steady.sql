\set ON_ERROR_STOP on
-- Each generated COPY is a separate autocommit statement. Repeated close
-- calls in one transaction accumulate retired relfilenodes and skew the cost.
SELECT format(
    'COPY (SELECT stage, seconds, cgroup_cpu_seconds, backend_cpu_seconds FROM probe_buffered_writer_empty(%L, 1)) TO STDOUT WITH (FORMAT csv);',
    'writer_probe.empty_target'
)
FROM generate_series(1, 1000)
\gexec
