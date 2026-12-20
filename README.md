# pg_parallel_bulkload

pg_parallel_bulkload is a parallel bulk loader for PostgreSQL 18, compatible with [pg_bulkload]. It supports the pg_bulkload input and writer modes, including `FUNCTION`, `TUPLE`, and `BUFFERED`. See the usage guide for the conditions that apply to each mode.

For `DIRECT` loads, worker processes share input processing, tuple conversion, heap writes, and B-tree construction. Increasing the worker count lets a load use more CPU cores. The speedup depends on the input, indexes, and storage.

## Benchmark

On this workload, `pg_parallel_bulkload` loaded **9,559,859 rows in 4.05 seconds** with 16 CPU cores. That is **10.2×** its one-core throughput and **5.9×** the measured throughput of `pg_bulkload` in `PARALLEL` mode.

| Benchmark data | Value |
| --- | ---: |
| Records in the input CSV | 9,559,859 |
| Input CSV size before compression | About 8 GiB |
| Target table before loading | Empty |
| Target table columns | 12 |
| B-tree indexes | 6, including the primary key |

![8 GiB load throughput at 1, 2, 4, 8, and 16 cores. pg_parallel_bulkload reaches 2.36 million rows per second at 16 cores.](docs/benchmark-throughput-04.png)

*Each step on the CPU axis doubles the core budget. Dotted lines connect measurements. Horizontal dashes use the 16-core measurements as reference levels. The `pg_bulkload PARALLEL` reference starts at 2 cores.*

| Load method | CPU budget (cores) | Median time (s) | Million rows/s | vs. indexed COPY |
| --- | ---: | ---: | ---: | ---: |
| COPY FROM (indexes in place) | 16 | 576.32 | 0.017 | 1.0× |
| COPY FROM, then CREATE INDEX | 16 | 60.69 | 0.158 | 9.5× |
| [pg_bulkload] DIRECT | 16 | 40.20 | 0.238 | 14.3× |
| [pg_bulkload] PARALLEL | 16 | 23.69 | 0.404 | 24.3× |
| [pg_bulkload] (earlier run) | 8 | 44.99 | 0.212 | 12.8× |
| [pg_bulkload] (earlier run) | 16 | 41.20 | 0.232 | 14.0× |
| pg_parallel_bulkload | 1 | 41.17 | 0.232 | 14.0× |
| pg_parallel_bulkload | 2 | 23.09 | 0.414 | 25.0× |
| pg_parallel_bulkload | 4 | 12.98 | 0.737 | 44.4× |
| pg_parallel_bulkload | 8 | 6.66 | 1.435 | 86.5× |
| pg_parallel_bulkload | 16 | 4.05 | 2.362 | 142.4× |

The benchmark ran on an AMD Ryzen AI Max+ 395. Times are medians of three runs and include index construction. The COPY and ppbl measurements used PostgreSQL 18.6.

The methods were measured in separate sessions using the same source rows and table layout. COPY and `pg_bulkload` read plain CSV. Both `pg_bulkload` configurations used `WRITER=DIRECT`, with `MULTI_PROCESS=NO` for DIRECT and `MULTI_PROCESS=YES` for PARALLEL. `pg_parallel_bulkload` used seekable Zstandard input prepared before timing, with one load worker and one merge worker per CPU core. The 2-core and 4-core ppbl measurements use an earlier development build. The earlier pg_bulkload measurements use the same input, with the writer configuration unspecified in the record.

[Docker benchmark setup](docs/docker.md#regression-tests-and-benchmarks)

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

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
