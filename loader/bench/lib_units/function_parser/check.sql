\set ON_ERROR_STOP on
DO $$
BEGIN
    IF (SELECT count(*) FROM function_probe.result) <> 24 THEN
        RAISE EXCEPTION 'FUNCTION parser stage count differs from 7 successes and 3 errors';
    END IF;
    IF EXISTS (
        SELECT fixture FROM (VALUES
            ('rows'), ('args'), ('default'), ('variadic'), ('null'),
            ('direct'), ('record'), ('stdin_error'), ('encoding_error'),
            ('strict_null_error')
        ) AS expected(fixture)
        EXCEPT SELECT fixture FROM function_probe.result
    ) OR EXISTS (
        SELECT fixture FROM function_probe.result
        EXCEPT SELECT fixture FROM (VALUES
            ('rows'), ('args'), ('default'), ('variadic'), ('null'),
            ('direct'), ('record'), ('stdin_error'), ('encoding_error'),
            ('strict_null_error')
        ) AS expected(fixture)
    ) THEN
        RAISE EXCEPTION 'FUNCTION parser fixture missing or unexpected';
    END IF;
    IF EXISTS (
        SELECT 1 FROM function_probe.result GROUP BY fixture
        HAVING count(*) <> CASE WHEN fixture LIKE '%_error' THEN 1 ELSE 3 END
            OR (fixture NOT LIKE '%_error' AND
                (count(*) FILTER (WHERE stage = 'function_init') <> 1 OR
                 count(*) FILTER (WHERE stage = 'function_read') <> 1 OR
                 count(*) FILTER (WHERE stage = 'function_term') <> 1))
    ) THEN
        RAISE EXCEPTION 'FUNCTION parser per-fixture stage count mismatch';
    END IF;
    IF EXISTS (
        SELECT 1 FROM function_probe.result
        WHERE (fixture IN ('rows', 'args', 'default', 'variadic', 'null', 'direct', 'record')
               AND status IS DISTINCT FROM 'ok')
           OR (fixture IN ('stdin_error', 'encoding_error', 'strict_null_error')
               AND (stage IS DISTINCT FROM 'function_init' OR status IS DISTINCT FROM 'error'))
    ) THEN
        RAISE EXCEPTION 'FUNCTION parser fixture status mismatch';
    END IF;
    IF EXISTS (
        SELECT 1 FROM function_probe.result
        WHERE fixture NOT LIKE '%_error'
          AND ((stage = 'function_init' AND output_hex IS DISTINCT FROM encode('ready:128'::bytea, 'hex'))
            OR (stage = 'function_term' AND output_hex IS DISTINCT FROM encode('closed:128'::bytea, 'hex'))
            OR (stage = 'function_read' AND right(
                convert_from(decode(output_hex, 'hex'), 'UTF8'), 11) IS DISTINCT FROM ':cycles=128'))
    ) THEN
        RAISE EXCEPTION 'FUNCTION parser cycle count mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'rows' AND stage = 'function_read')
        LIKE '20000:200010000:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser 20k row fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'args' AND stage = 'function_read')
        LIKE '3:606:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser arguments fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'default' AND stage = 'function_read')
        LIKE '2:1003:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser default fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'variadic' AND stage = 'function_read')
        LIKE '3:2106:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser variadic fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'null' AND stage = 'function_read')
        LIKE '1:801:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser NULL argument fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'direct' AND stage = 'function_read')
        LIKE '20000:200010000:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser direct fixture fingerprint mismatch';
    END IF;
    IF (SELECT convert_from(decode(output_hex, 'hex'), 'UTF8')
        FROM function_probe.result WHERE fixture = 'record' AND stage = 'function_read')
        LIKE '3:2706:%' IS DISTINCT FROM true THEN
        RAISE EXCEPTION 'FUNCTION parser RECORD fingerprint mismatch';
    END IF;
END $$;
