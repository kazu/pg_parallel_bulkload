\set ON_ERROR_STOP on
:decision PREPARED 'prepared_crash';
SELECT (SELECT count(*) FROM truncate_test.ppbl) = :'expected'::bigint
   AND NOT EXISTS (SELECT * FROM truncate_test.ppbl EXCEPT ALL SELECT * FROM truncate_test.upstream)
   AND NOT EXISTS (SELECT * FROM truncate_test.upstream EXCEPT ALL SELECT * FROM truncate_test.ppbl) AS matches \gset
\if :matches
\else
\echo prepared transaction result mismatch
SELECT 1 / 0;
\endif
