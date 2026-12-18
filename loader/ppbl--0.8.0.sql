\echo Use "CREATE EXTENSION ppbl CASCADE" to load this file. \quit

CREATE FUNCTION load(
    IN options text[], OUT skip bigint, OUT count bigint, OUT parse_errors bigint,
    OUT duplicate_new bigint, OUT duplicate_old bigint,
    OUT system_time float8, OUT user_time float8, OUT duration float8
) AS 'MODULE_PATHNAME', 'ppbl_load' LANGUAGE C VOLATILE STRICT;
