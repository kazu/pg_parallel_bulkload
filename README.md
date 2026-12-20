# pg_parallel_bulkload

`pg_parallel_bulkload` (ppbl) is a parallel bulk loader for PostgreSQL.

It extends [pg_bulkload] `DIRECT` loads by distributing input reading, row conversion, table writes, and B-tree index construction across CPU cores.

On a physical 16-core machine running PostgreSQL 18, ppbl **loaded 9.56 million rows (about 8 GiB) and built six B-tree indexes in 4.05 seconds**. At 16 cores, ppbl delivered **10.2× the throughput of a single-core run**.

At the same 16-core budget, ppbl was **5.9× faster** than `pg_bulkload PARALLEL` and **6.7× faster** than `pg_fastload` with `NOT NULL`.

It was **15× faster** than `COPY` followed by index construction and **142× faster** than `COPY` into a table with indexes.

![8 GiB load throughput at 1, 2, 4, 8, and 16 cores. pg_parallel_bulkload reaches 2.36 million rows per second at 16 cores.](docs/benchmark-throughput-11.png)

*Throughput from load times. ppbl used precompressed input. For `pg_fastload`, ▲ has `NOT NULL` (serial); ○ has no `NOT NULL` and runs in parallel from 2 cores.*

<details>
<summary>Benchmark conditions and results</summary>

| Benchmark data | Value |
| --- | ---: |
| Records in the input CSV | 9,559,859 |
| Input CSV size before compression | About 8 GiB |
| Target table before loading | Empty |
| Target table columns | 12 |
| B-tree indexes | 6, including the primary key |

| Load method | CPU budget (cores) | Median time (s) | Million rows/s | vs. indexed COPY |
| --- | ---: | ---: | ---: | ---: |
| COPY FROM (indexes in place) | 16 | 576.32 | 0.017 | 1.0× |
| COPY FROM, then CREATE INDEX | 16 | 60.69 | 0.158 | 9.5× |
| [pg_bulkload] DIRECT | 16 | 40.20 | 0.238 | 14.3× |
| [pg_bulkload] PARALLEL | 16 | 23.69 | 0.404 | 24.3× |
| [pg_fastload] v1.0.0, serial fallback | 16 | 27.11 | 0.353 | 21.3× |
| pg_parallel_bulkload | 1 | 41.17 | 0.232 | 14.0× |
| pg_parallel_bulkload | 2 | 23.09 | 0.414 | 25.0× |
| pg_parallel_bulkload | 4 | 12.98 | 0.737 | 44.4× |
| pg_parallel_bulkload | 8 | 6.66 | 1.435 | 86.5× |
| pg_parallel_bulkload | 16 | 4.05 | 2.362 | 142.4× |

Each method was measured three times on an AMD Ryzen AI Max+ 395; the table shows median load times including index construction.

[Reproduce the benchmark with Docker](docs/docker.md#regression-tests-and-benchmarks)

</details>

Supported input and writer modes include `FUNCTION`, `TUPLE`, and `BUFFERED`. See the [usage guide](docs/usage.md) for mode requirements.

## Install on PostgreSQL 18

Put the target server's `pg_config` on your PATH and install the [build dependencies](docs/usage.md#install-from-source). These commands work in Bash, Zsh, and Nushell.

```sh
make
sudo make install
```

Run `make deb` to build a Debian package. See [how to build and install the package](docs/usage.md#use-the-debian-package).

## Load your first CSV

Create a two-row CSV and convert it to seekable Zstandard. Skip the first command if seekzstdsep is installed.

```sh
cargo install seekzstdsep --version 0.9.0 --locked
printf '1,alpha\n2,beta\n' > rows.csv
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

Put `rows.csv.seek.zst` where the PostgreSQL server can read it. Run this SQL as a database administrator, replacing `INPUT` with that file's absolute path on the server.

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
SELECT * FROM import_rows ORDER BY id;
```

The load reports 2 rows and 0 parse errors. The final query shows `1, alpha` and `2, beta`.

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
[pg_fastload]: https://github.com/yuansong/pg_fastload
