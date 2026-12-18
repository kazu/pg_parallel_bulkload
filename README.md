# pg_parallel_bulkload

A PostgreSQL 18 bulk loader compatible with pg_bulkload. It supports the pg_bulkload input and writer modes, including `FUNCTION`, `TUPLE`, and `BUFFERED`. See the usage guide for the conditions that apply to each mode.

For `DIRECT` loads, worker processes share input processing, tuple conversion, heap writes, and B-tree construction. Increasing the worker count lets a load use more CPU cores. The speedup depends on the input, indexes, and storage.

In one benchmark, loading 9,559,859 rows into an empty table with six B-tree indexes took **41.17 seconds with 1 CPU and 4.05 seconds with 16 CPUs**. Both runs used the same seekable Zstandard input and development snapshot (`1c9863ad`) on PostgreSQL 18.6. The figures are medians of three end-to-end runs per setting, with one load worker and one merge worker per CPU.

## Install on PostgreSQL 18

Put the target server's `pg_config` on your PATH and install the [build dependencies](docs/usage.md#install-from-source). These commands work in Bash, Zsh, and Nushell.

```sh
make
sudo make install
```

Run `make deb` to build a Debian package. See [how to build and install the package](docs/usage.md#use-the-debian-package).

## Load your first CSV

Create `rows.csv` with two lines, `1,alpha` and `2,beta`, with no header, then convert it to seekable Zstandard. If seekzstdsep is already installed, start with the second command. Both commands work in Bash, Zsh, and Nushell.

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

Put the converted file where the PostgreSQL server can read it. Run the SQL below as a database administrator and replace `INPUT` with the file's absolute path on the server.

```sql
CREATE EXTENSION ppbl CASCADE;
CREATE TABLE import_rows (id bigint PRIMARY KEY, label text NOT NULL);

SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/path/on/server/rows.csv.seek.zst',
    'OUTPUT=import_rows',
    'TYPE=CSV',
    'WRITER=DIRECT',
    'PARALLEL_WORKERS=4'
]);
```

The query returns 2 loaded rows and 0 parse errors.

## Documentation

- [Installation details, pg_bulkload CLI integration, options, and multi-file input](docs/usage.md)
- [Docker Compose setup, regression tests, and benchmarks](docs/docker.md)

## Repository layout

- [loader/](loader/) contains the PostgreSQL module and SQL regression tests.
- [ring/](ring/) contains the worker ring and input, sorting, and recovery code.
- [libpgbulkload/](libpgbulkload/) and [vendor/pg_bulkload/](vendor/pg_bulkload) provide the pg_bulkload library used by the loader.
- [docker/](docker/) contains the Docker configuration. [parity/](parity/) contains comparison tests, and [parallel/](parallel/) and [bench/](bench/) contain parallel-load tests and benchmarks.
- [debian/](debian/) contains the Debian packaging files.

## Reading the source

- [ppbl_load](loader/src/lib.rs) is the SQL entry point. [load.rs](loader/src/load.rs) handles loading, worker coordination, and the merge phase.
- The B-tree path goes from sampling and sorting through run creation and merging to page construction and subtree linking. [Sample keys](loader/src/sample.rs) · [sorted runs](loader/src/runs.rs) · [merge](loader/src/merge.rs) · [build pages](loader/src/btbuild.rs) · [link subtrees](loader/src/link.rs)
