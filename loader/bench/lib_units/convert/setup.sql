DROP SCHEMA IF EXISTS lib_units_convert CASCADE;
CREATE SCHEMA lib_units_convert;

CREATE TABLE lib_units_convert.int4_target (v integer);
CREATE TABLE lib_units_convert.numeric_target (v numeric(6, 2));
CREATE TABLE lib_units_convert.text_target (v text);
CREATE TABLE lib_units_convert.varchar_target (v varchar(4));
CREATE TABLE lib_units_convert.date_target (v date);
CREATE TABLE lib_units_convert.notnull_target (v integer NOT NULL);
CREATE TABLE lib_units_convert.check_target (v integer CHECK (v > 0));
CREATE TABLE lib_units_convert.two_target (v integer, w text);

CREATE FUNCTION lib_units_convert.add_one(integer)
RETURNS lib_units_convert.int4_target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW($1 + 1)::lib_units_convert.int4_target $$;

CREATE FUNCTION lib_units_convert.strict_add_one(integer)
RETURNS lib_units_convert.int4_target
LANGUAGE SQL IMMUTABLE STRICT
AS $$ SELECT ROW($1 + 1)::lib_units_convert.int4_target $$;

CREATE FUNCTION lib_units_convert.add_default(integer, integer DEFAULT 5)
RETURNS lib_units_convert.int4_target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT ROW($1 + $2)::lib_units_convert.int4_target $$;

CREATE FUNCTION lib_units_convert.return_null(integer)
RETURNS lib_units_convert.int4_target
LANGUAGE SQL IMMUTABLE
AS $$ SELECT NULL::lib_units_convert.int4_target $$;

CREATE FUNCTION lib_units_convert.division(integer)
RETURNS lib_units_convert.int4_target
LANGUAGE SQL VOLATILE
AS $$ SELECT ROW(10 / $1)::lib_units_convert.int4_target $$;

CREATE FUNCTION lib_units_convert.probe_former_value(regclass, text, integer, integer)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_former_value'
LANGUAGE C STRICT;

CREATE FUNCTION lib_units_convert.probe_constraints(regclass, integer, boolean, integer)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_checker_constraints'
LANGUAGE C;

CREATE FUNCTION lib_units_convert.probe_filter_tuple(regclass, text, integer, integer)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_filter_tuple'
LANGUAGE C;

CREATE FUNCTION lib_units_convert.probe_tupledesc_match(regclass, regclass)
RETURNS TABLE(output_hex text, seconds float8, cpu_seconds float8, status text)
AS '$libdir/ppbl', 'probe_convert_tupledesc_match'
LANGUAGE C STRICT;
