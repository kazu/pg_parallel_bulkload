-- Run as the test cluster superuser; this matrix is separate from run.sql.
DROP SCHEMA IF EXISTS lib_units_acl CASCADE;
DROP TABLE IF EXISTS public.lib_units_acl_target CASCADE;
DROP FUNCTION IF EXISTS public.probe_convert_filter_init_acl(regclass, text);
DO $$
DECLARE
    role_name text;
BEGIN
    FOREACH role_name IN ARRAY ARRAY[
        'lib_units_acl_allowed', 'lib_units_acl_noexec',
        'lib_units_acl_nousage', 'lib_units_acl_owner'
    ] LOOP
        IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = role_name) THEN
            EXECUTE format('DROP OWNED BY %I', role_name);
            EXECUTE format('DROP ROLE %I', role_name);
        END IF;
    END LOOP;
END $$;

CREATE ROLE lib_units_acl_allowed NOLOGIN;
CREATE ROLE lib_units_acl_noexec NOLOGIN;
CREATE ROLE lib_units_acl_nousage NOLOGIN;
CREATE ROLE lib_units_acl_owner NOLOGIN;

CREATE TABLE public.lib_units_acl_target (v integer);
CREATE SCHEMA lib_units_acl;
CREATE FUNCTION lib_units_acl.add_one(integer)
RETURNS public.lib_units_acl_target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW($1 + 1)::public.lib_units_acl_target $$;
REVOKE ALL ON FUNCTION lib_units_acl.add_one(integer) FROM PUBLIC;

GRANT USAGE ON SCHEMA public TO
    lib_units_acl_allowed, lib_units_acl_noexec,
    lib_units_acl_nousage, lib_units_acl_owner;
GRANT USAGE ON SCHEMA lib_units_acl TO
    lib_units_acl_allowed, lib_units_acl_noexec, lib_units_acl_owner;
GRANT EXECUTE ON FUNCTION lib_units_acl.add_one(integer)
    TO lib_units_acl_allowed, lib_units_acl_nousage;

GRANT CREATE ON SCHEMA lib_units_acl TO lib_units_acl_owner;
ALTER FUNCTION lib_units_acl.add_one(integer) OWNER TO lib_units_acl_owner;
REVOKE CREATE ON SCHEMA lib_units_acl FROM lib_units_acl_owner;

CREATE FUNCTION public.probe_convert_filter_init_acl(regclass, text)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_filter_init_acl'
LANGUAGE C STRICT;

GRANT EXECUTE ON FUNCTION public.probe_convert_filter_init_acl(regclass, text)
    TO lib_units_acl_allowed, lib_units_acl_noexec,
       lib_units_acl_nousage, lib_units_acl_owner;
