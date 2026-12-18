\set ON_ERROR_STOP on
SELECT :'kind' IN ('duplicate_old', 'duplicate_new', 'filter') AS needs_stage,
       :'kind' = 'duplicate_new' AS keep_new,
       :'kind' = 'filter' AS is_filter,
       :'kind' = 'toast' AS is_toast,
       :'loader' = 'copy_build' AS build_indexes \gset
\if :build_indexes
\o /bench-data/rebuild.sql
SELECT CASE WHEN indisprimary THEN
    'ALTER TABLE bench.packed ADD PRIMARY KEY (seq);'
    ELSE pg_get_indexdef(indexrelid) || ';' END
FROM pg_index WHERE indrelid = 'bench.packed'::regclass ORDER BY indexrelid;
\o
SELECT format('DROP INDEX %s', indexrelid::regclass)
FROM pg_index WHERE indrelid = 'bench.packed'::regclass AND NOT indisprimary \gexec
ALTER TABLE bench.packed DROP CONSTRAINT packed_pkey;
\endif
\if :needs_stage
CREATE TEMP TABLE staging (LIKE bench.packed);
ALTER TABLE staging ADD COLUMN ordinal bigint GENERATED ALWAYS AS IDENTITY;
COPY staging (seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540) FROM :'input' WITH (FORMAT csv);
\if :is_filter
INSERT INTO bench.packed SELECT (bench.apply_filter(seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540)).*
FROM staging ORDER BY ordinal;
\else
\if :keep_new
INSERT INTO bench.packed SELECT DISTINCT ON (seq) seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540
FROM staging ORDER BY seq, ordinal DESC;
\else
INSERT INTO bench.packed SELECT DISTINCT ON (seq) seq,ts,key15,key14,key20,n1,n2,n3,n4,s60,s192,s540
FROM staging ORDER BY seq, ordinal;
\endif
\endif
\else
\if :is_toast
COPY bench.packed FROM :'input' WITH (FORMAT csv);
\else
SELECT :'kind' = 'fixed' AS is_fixed \gset
\if :is_fixed
COPY bench.packed FROM PROGRAM '/bench-data/generate convert /bench-data/fixed-input.data'
WITH (FORMAT csv);
\else
COPY bench.packed FROM :'input' WITH (FORMAT csv);
\endif
\endif
\endif
\if :build_indexes
\i /bench-data/rebuild.sql
\endif
