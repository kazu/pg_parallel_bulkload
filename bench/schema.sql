\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_bulkload;
CREATE SCHEMA IF NOT EXISTS bench;
DROP TABLE IF EXISTS bench.packed CASCADE;
-- the load's target (kazu, 2026-10-25): one table packing the targets'
-- columns; the strings keyed by an index are COLLATE "C"
CREATE TABLE bench.packed (
    seq     bigint      NOT NULL PRIMARY KEY,
    ts      timestamp   NOT NULL,
    key15   varchar(15) COLLATE "C",
    key14   varchar(14) COLLATE "C",
    key20   varchar(20) COLLATE "C",
    n1      integer,
    n2      integer,
    n3      integer,
    n4      integer,
    s60     varchar(60),
    s192    varchar(192),
    s540    varchar(540)
);
CREATE INDEX packed_ts    ON bench.packed (ts);
CREATE INDEX packed_key15 ON bench.packed (key15);
SELECT :'kind' = 'toast' AS is_toast,
       :'kind' IN ('indexes', 'tbl') AS is_indexes,
       :'kind' = 'check' AS is_check,
       :'kind' = 'special' AS is_special,
       :'kind' = 'collation' AS is_collation,
       :'kind' = 'filter' AS is_filter \gset
\if :is_toast
ALTER TABLE bench.packed ADD COLUMN body text NOT NULL;
ALTER TABLE bench.packed ADD COLUMN blob bytea NOT NULL;
\endif
\if :is_indexes
CREATE INDEX packed_key14 ON bench.packed (key14);
CREATE INDEX packed_key20 ON bench.packed (key20);
CREATE INDEX packed_n1    ON bench.packed (n1);
\endif
\if :is_check
ALTER TABLE bench.packed ADD CHECK (seq <> 0 AND n2 BETWEEN 0 AND 96);
\endif
\if :is_special
CREATE INDEX packed_partial ON bench.packed (seq) WHERE n2 < 48;
CREATE INDEX packed_expression ON bench.packed (lower(key15));
CREATE INDEX packed_include ON bench.packed (n1) INCLUDE (key15, ts);
\endif
\if :is_collation
CREATE COLLATION IF NOT EXISTS bench.icu (provider = icu, locale = 'en-US');
DROP INDEX bench.packed_key15;
CREATE INDEX packed_key15 ON bench.packed (key15 COLLATE bench.icu);
\endif
\if :is_filter
CREATE FUNCTION bench.apply_filter(bigint, timestamp, varchar, varchar, varchar,
                                   integer, integer, integer, integer,
                                   varchar, varchar, varchar)
RETURNS bench.packed LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
SELECT $1, $2, upper($3), $4, $5, $6, $7, $8, $9, $10, $11, $12
$$;
\endif
