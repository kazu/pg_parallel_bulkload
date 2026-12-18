\i /parallel/crash-prepare.sql
DROP INDEX parity.actual_label;
CREATE INDEX actual_label ON parity.actual ((left(label, 20)));
ALTER TABLE parity.actual ALTER COLUMN label SET STORAGE EXTERNAL;
UPDATE parity.actual SET label = repeat(md5('seed'), 300) WHERE id = -1;
TRUNCATE parity.before;
INSERT INTO parity.before SELECT * FROM parity.actual;
DROP TABLE parity.after;
CREATE TABLE parity.after AS SELECT * FROM parity.before UNION ALL
    SELECT n, repeat(md5(n::text), 300), n % 10 FROM generate_series(1, :rows) n;
COPY (SELECT n, repeat(md5(n::text), 300), n % 10 FROM generate_series(1, :rows) n)
    TO '/parity-data/crash-input.csv' WITH (FORMAT csv);
