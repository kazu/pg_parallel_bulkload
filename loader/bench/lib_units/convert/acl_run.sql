-- Run with psql -q -t -A -v variant=lib|rust -v rep=1..3 after acl_setup.sql.
-- Keep this matrix out of the automatic equality comparison: the legacy C
-- uses NamespaceRelationId for the function ACL lookup on PG16+.
SET ROLE lib_units_acl_allowed;
COPY (
SELECT 'allowed', 'filter_init_acl', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM public.probe_convert_filter_init_acl(
    'public.lib_units_acl_target'::regclass,
    'lib_units_acl.add_one(integer)') AS p
) TO STDOUT WITH CSV;
RESET ROLE;

SET ROLE lib_units_acl_noexec;
COPY (
SELECT 'noexec', 'filter_init_acl', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM public.probe_convert_filter_init_acl(
    'public.lib_units_acl_target'::regclass,
    'lib_units_acl.add_one(integer)') AS p
) TO STDOUT WITH CSV;
RESET ROLE;

SET ROLE lib_units_acl_nousage;
COPY (
SELECT 'nousage', 'filter_init_acl', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM public.probe_convert_filter_init_acl(
    'public.lib_units_acl_target'::regclass,
    'lib_units_acl.add_one(integer)') AS p
) TO STDOUT WITH CSV;
RESET ROLE;

SET ROLE lib_units_acl_owner;
COPY (
SELECT 'owner', 'filter_init_acl', :'variant', :rep,
       p.seconds, p.cpu_seconds, p.status, p.output_hex
FROM public.probe_convert_filter_init_acl(
    'public.lib_units_acl_target'::regclass,
    'lib_units_acl.add_one(integer)') AS p
) TO STDOUT WITH CSV;
RESET ROLE;
