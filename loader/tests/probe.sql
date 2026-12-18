-- Probe for loader/src/worker_pool.rs: workers must see the leader's database,
-- roles, snapshot, transaction ID, transaction timestamp and GUCs, join its
-- lock group and run read-only; the leader must stay free of parallel-mode
-- restrictions; a failing worker must surface as the leader's ERROR with its
-- SQLSTATE and leave no worker behind.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS probe CASCADE;
CREATE SCHEMA probe;
CREATE TABLE probe.locked (id int);
CREATE SEQUENCE probe.seq;
CREATE FUNCTION probe.load_workers(int, regclass, regclass, bool)
RETURNS TABLE (
    worker int, pid int, dbid oid, authenticated oid, session_user_id oid,
    current_user_id oid, worker_xmin xid, worker_xmin_again xid, worker_xid xid,
    leader_xmin xid, leader_xid xid, xact_ts timestamptz, leader_xact_ts timestamptz,
    search_path text, opened_locked_table bool, read_only bool, leader_nextval bigint
) AS '$libdir/ppbl', 'probe_load_workers' LANGUAGE C STRICT;

BEGIN;
SET LOCAL search_path = probe, public;
SET LOCAL statement_timeout = '60s';
CREATE TEMP TABLE result AS SELECT * FROM probe.load_workers(4, 'probe.locked', 'probe.seq', false);
SELECT count(*) AS workers,
       count(DISTINCT pid) AS distinct_pids,
       bool_and(pid <> pg_backend_pid()) AS other_processes,
       bool_and(dbid = (SELECT oid FROM pg_database WHERE datname = current_database())) AS same_db,
       bool_and(authenticated = (SELECT oid FROM pg_roles WHERE rolname = session_user)) AS same_authenticated,
       bool_and(session_user_id = (SELECT oid FROM pg_roles WHERE rolname = session_user)) AS same_session_user,
       bool_and(current_user_id = (SELECT oid FROM pg_roles WHERE rolname = current_user)) AS same_current_user,
       bool_and(worker_xmin = leader_xmin AND worker_xmin_again = leader_xmin) AS same_snapshot,
       bool_and(worker_xid = leader_xid AND leader_xid = pg_current_xact_id()::text::xid) AS same_xid,
       bool_and(xact_ts = leader_xact_ts AND leader_xact_ts = now()) AS same_now,
       bool_and(search_path = 'probe, public') AS same_search_path,
       bool_and(opened_locked_table) AS lock_group,
       bool_and(read_only) AS read_only,
       max(leader_nextval) AS leader_nextval
FROM result;
COMMIT;

-- a worker error must become the leader's error, with the worker's SQLSTATE
\set ON_ERROR_STOP off
BEGIN;
SET LOCAL statement_timeout = '60s';
SELECT count(*) FROM probe.load_workers(2, 'probe.locked', 'probe.seq', true);
\echo worker failure sqlstate: :LAST_ERROR_SQLSTATE
ROLLBACK;
\set ON_ERROR_STOP on

SELECT count(*) AS remaining_workers
FROM pg_stat_activity WHERE backend_type = 'pg_parallel_bulkload worker';
SELECT last_value AS sequence_after FROM probe.seq;

-- contrast: the same nextval() fails for a leader in parallel mode
CREATE FUNCTION probe.nextval_in_parallel_mode(regclass) RETURNS bigint
AS '$libdir/ppbl', 'probe_nextval_in_parallel_mode' LANGUAGE C STRICT;
\set ON_ERROR_STOP off
SELECT probe.nextval_in_parallel_mode('probe.seq');
\echo parallel mode nextval sqlstate: :LAST_ERROR_SQLSTATE
\set ON_ERROR_STOP on
SELECT last_value AS sequence_unchanged FROM probe.seq;
