\set ON_ERROR_STOP on
CREATE OR REPLACE FUNCTION probe_writer_verify_target(regclass, bigint)
RETURNS bigint AS '$libdir/ppbl', 'probe_writer_verify_target'
LANGUAGE C STRICT;
CREATE OR REPLACE FUNCTION probe_writer_truncate_table(regclass)
RETURNS bigint AS '$libdir/ppbl', 'probe_writer_truncate_table'
LANGUAGE C STRICT;
CREATE OR REPLACE FUNCTION probe_writer_param(text, text, text, text)
RETURNS bigint AS '$libdir/ppbl', 'probe_writer_param'
LANGUAGE C STRICT;
CREATE SCHEMA IF NOT EXISTS writer_contract;
DROP TABLE IF EXISTS writer_contract.child CASCADE;
DROP TABLE IF EXISTS writer_contract.parent CASCADE;
DROP TABLE IF EXISTS writer_contract.partitioned CASCADE;
DROP TABLE IF EXISTS writer_contract.heap CASCADE;
DROP VIEW IF EXISTS writer_contract.view_target CASCADE;
DROP MATERIALIZED VIEW IF EXISTS writer_contract.materialized CASCADE;
DROP SEQUENCE IF EXISTS writer_contract.sequence_target CASCADE;
DO $role$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'writer_contract_insert') THEN
        CREATE ROLE writer_contract_insert;
    END IF;
END $role$;
CREATE TABLE writer_contract.heap (id integer);
CREATE TABLE writer_contract.partitioned (id integer) PARTITION BY RANGE (id);
CREATE VIEW writer_contract.view_target AS SELECT id FROM writer_contract.heap;
CREATE MATERIALIZED VIEW writer_contract.materialized AS SELECT id FROM writer_contract.heap;
CREATE SEQUENCE writer_contract.sequence_target;
GRANT USAGE ON SCHEMA writer_contract TO writer_contract_insert;
GRANT INSERT ON writer_contract.heap TO writer_contract_insert;
CREATE TABLE writer_contract.results (
    scenario text PRIMARY KEY,
    sqlstate text NOT NULL,
    message text NOT NULL
);
GRANT INSERT ON writer_contract.results TO writer_contract_insert;
DO $oracle$
DECLARE
    item record;
BEGIN
    FOR item IN
        SELECT * FROM (VALUES
            ('heap', 'writer_contract.heap', 0::bigint),
            ('partitioned', 'writer_contract.partitioned', 0::bigint),
            ('view', 'writer_contract.view_target', 0::bigint),
            ('materialized', 'writer_contract.materialized', 0::bigint),
            ('sequence', 'writer_contract.sequence_target', 0::bigint)
        ) AS x(scenario, target, max_dup_errors)
    LOOP
        BEGIN
            PERFORM probe_writer_verify_target(item.target::regclass, item.max_dup_errors);
            INSERT INTO writer_contract.results VALUES (item.scenario, '00000', 'ok');
        EXCEPTION WHEN OTHERS THEN
            INSERT INTO writer_contract.results VALUES (item.scenario, SQLSTATE, SQLERRM);
        END;
    END LOOP;
END
$oracle$;
SET ROLE writer_contract_insert;
DO $oracle$
DECLARE
    scenario text;
    max_errors bigint;
BEGIN
    FOR scenario, max_errors IN
        SELECT * FROM (VALUES ('insert_only', 0::bigint), ('insert_and_delete', 1::bigint)) AS x(a, b)
    LOOP
        BEGIN
            PERFORM probe_writer_verify_target('writer_contract.heap'::regclass, max_errors);
            INSERT INTO writer_contract.results VALUES (scenario, '00000', 'ok');
        EXCEPTION WHEN OTHERS THEN
            INSERT INTO writer_contract.results VALUES (scenario, SQLSTATE, SQLERRM);
        END;
    END LOOP;
END
$oracle$;
RESET ROLE;
SELECT scenario, sqlstate, message FROM writer_contract.results ORDER BY scenario;

CREATE TABLE writer_contract.parent (id integer PRIMARY KEY);
CREATE TABLE writer_contract.child (id integer REFERENCES writer_contract.parent(id));
INSERT INTO writer_contract.parent VALUES (1);
INSERT INTO writer_contract.child VALUES (1);
DO $oracle$
BEGIN
    BEGIN
        PERFORM probe_writer_truncate_table('writer_contract.parent'::regclass);
        INSERT INTO writer_contract.results VALUES ('truncate_fk', '00000', 'ok');
    EXCEPTION WHEN OTHERS THEN
        INSERT INTO writer_contract.results VALUES ('truncate_fk', SQLSTATE, SQLERRM);
    END;
END
$oracle$;
SELECT scenario, sqlstate, message FROM writer_contract.results WHERE scenario = 'truncate_fk';
SELECT count(*) AS parent_rows FROM writer_contract.parent;
INSERT INTO writer_contract.heap VALUES (1);
BEGIN;
SELECT probe_writer_truncate_table('writer_contract.heap'::regclass);
INSERT INTO writer_contract.heap VALUES (2);
ROLLBACK;
SELECT count(*) AS heap_rows_after_rollback FROM writer_contract.heap;

-- WriterParam's ASSERT_ONCE contract is separate from the performance probe.
DO $oracle$
DECLARE
    item record;
    actual_state text;
    actual_message text;
BEGIN
    FOR item IN
        SELECT * FROM (VALUES
            ('duplicate_output', 'TABLE', 'writer_contract.heap', 'OUTPUT', 'writer_contract.heap', 'duplicate OUTPUT specified'),
            ('duplicate_badfile', 'DUPLICATE_BADFILE', '/tmp/ppbl-first.bad', 'DUPLICATE_BADFILE', '/tmp/ppbl-second.bad', 'duplicate DUPLICATE_BADFILE specified'),
            ('duplicate_errors', 'DUPLICATE_ERRORS', '1', 'DUPLICATE_ERRORS', '2', 'duplicate DUPLICATE_ERRORS specified')
        ) AS x(scenario, first_keyword, first_value, second_keyword, second_value, expected_message)
    LOOP
        actual_state := '00000';
        actual_message := 'ok';
        BEGIN
            PERFORM probe_writer_param(item.first_keyword, item.first_value, item.second_keyword, item.second_value);
        EXCEPTION WHEN OTHERS THEN
            GET STACKED DIAGNOSTICS actual_state = RETURNED_SQLSTATE, actual_message = MESSAGE_TEXT;
        END;
        IF actual_state <> '22023' OR actual_message <> item.expected_message THEN
            RAISE EXCEPTION '%: expected 22023 / %, got % / %',
                item.scenario, item.expected_message, actual_state, actual_message;
        END IF;
        INSERT INTO writer_contract.results VALUES (item.scenario, actual_state, actual_message);
    END LOOP;
END
$oracle$;
SELECT scenario, sqlstate, message FROM writer_contract.results WHERE scenario LIKE 'duplicate_%' ORDER BY scenario;
