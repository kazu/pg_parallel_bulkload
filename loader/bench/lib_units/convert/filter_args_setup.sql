-- Correctness-only cases for ParseFunction's optional argument list.
DROP SCHEMA IF EXISTS lib_units_filter_args CASCADE;
CREATE SCHEMA lib_units_filter_args;

CREATE TABLE lib_units_filter_args.target (v integer);

CREATE FUNCTION lib_units_filter_args.unique_filter(integer)
RETURNS lib_units_filter_args.target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW($1 + 1)::lib_units_filter_args.target $$;

CREATE FUNCTION lib_units_filter_args.overloaded(integer)
RETURNS lib_units_filter_args.target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW($1 + 1)::lib_units_filter_args.target $$;

CREATE FUNCTION lib_units_filter_args.overloaded(text)
RETURNS lib_units_filter_args.target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW(length($1))::lib_units_filter_args.target $$;

CREATE FUNCTION lib_units_filter_args.probe_filter_init(regclass, text)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_filter_init_acl'
LANGUAGE C STRICT;
