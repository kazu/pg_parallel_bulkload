\set ON_ERROR_STOP on
CREATE TABLE binary_probe.measure AS
SELECT * FROM probe_legacy_binary_sink('/tmp/ppbl-unit-binary/output.bin', 500000);
COPY (
    SELECT 'int4_char_500k' AS fixture, m.stage, :'variant' AS variant,
           :rep::integer AS rep, m.seconds, m.cpu_seconds, 'ok' AS status,
           CASE WHEN m.stage = 'binary_close' THEN
               encode(
                   convert_to(lpad(length(data.body)::text, 12, '0'), 'UTF8')
                   || data.body
                   || convert_to(lpad(length(ctl.body)::text, 12, '0'), 'UTF8')
                   || ctl.body,
                   'hex'
               )
           ELSE '' END AS output_hex
    FROM binary_probe.measure AS m
    CROSS JOIN LATERAL (
        SELECT pg_read_binary_file('/tmp/ppbl-unit-binary/output.bin') AS body
    ) AS data
    CROSS JOIN LATERAL (
        SELECT pg_read_binary_file('/tmp/ppbl-unit-binary/output.bin.ctl') AS body
    ) AS ctl
) TO STDOUT WITH CSV;
