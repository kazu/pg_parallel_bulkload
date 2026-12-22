\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION probe_loadstatus_bytes(regclass, integer, integer)
RETURNS bytea
AS '$libdir/ppbl', 'probe_loadstatus_bytes' LANGUAGE C STRICT;
COPY (
    SELECT octet_length(q.record) AS bytes,
           encode(q.record, 'hex') AS record_hex
    FROM (
        SELECT probe_loadstatus_bytes('writer_probe.source'::regclass, 7, 11)
               AS record
    ) AS q
) TO STDOUT WITH (FORMAT csv);
