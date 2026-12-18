\set ON_ERROR_STOP on
SELECT NOT EXISTS ((TABLE parity.actual EXCEPT ALL TABLE parity.before)
                   UNION ALL (TABLE parity.before EXCEPT ALL TABLE parity.actual)) AS before,
       NOT EXISTS ((TABLE parity.actual EXCEPT ALL TABLE parity.after)
                   UNION ALL (TABLE parity.after EXCEPT ALL TABLE parity.actual)) AS after \gset
\if :after
\set reference parity.after
\else
\if :before
\set reference parity.before
\else
\echo INTERMEDIATE_STATE
DO $$ BEGIN RAISE EXCEPTION 'intermediate state'; END $$;
\endif
\endif
\echo before=:before after=:after
SELECT CASE WHEN :'stage' = 'postcommit' THEN :'after'::boolean
            ELSE :'before'::boolean END AS correct_stage \gset
\if :correct_stage
\else
DO $$ BEGIN RAISE EXCEPTION 'unexpected state for the confirmed crash stage'; END $$;
\endif
\set target parity.actual
\ir check.sql
SET enable_seqscan=off;
SET enable_bitmapscan=off;
SELECT count(*) AS index_count FROM parity.actual WHERE id > -2;
