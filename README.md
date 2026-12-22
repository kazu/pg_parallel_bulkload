# pg_parallel_bulkload

`pg_parallel_bulkload` (ppbl) v0.11.0 is a parallel bulk loader for PostgreSQL 19.

The PostgreSQL 19 package includes ppbl and does not require an upstream pg_bulkload installation.

It extends [pg_bulkload] `DIRECT` loads by distributing input reading, row conversion, table writes, and B-tree index construction across CPU cores.

## Benchmark on PostgreSQL 19.0

On evo-x2, each load inserted the same 9,559,859 rows (about 8 GiB as plain CSV) into an empty table with six B-tree indexes. The runs used PostgreSQL 19.0 and development snapshot `479108bf`, with data checksums enabled and `wal_level=minimal`. ppbl `DIRECT` read seekable Zstandard input, with load and merge worker counts each matching the allocated physical core count. COPY read plain CSV in one statement with 16 physical cores allocated.

| Loader | Allocated physical cores | Median load time | Median average busy cores |
| --- | ---: | ---: | ---: |
| ppbl `DIRECT` | 1 | 41.067 s | 0.96 |
| ppbl `DIRECT` | 2 | 21.553 s | 1.86 |
| ppbl `DIRECT` | 4 | 12.253 s | 3.47 |
| ppbl `DIRECT` | 8 | 7.413 s | 6.65 |
| ppbl `DIRECT` | 16 | 4.615 s | 11.46 |
| COPY | 16 | 530.084 s | 0.60 |

Each setting ran three times. Load time is elapsed time for the SQL invocation; input preparation and post-load validation are excluded. Average busy cores for each trial is its cgroup CPU seconds divided by its elapsed seconds. Row data and all six indexes passed validation in every trial. The three COPY runs ranged from 484.170 to 601.363 s. Under these conditions, the median for 16-core ppbl was about 115 times faster than the COPY median.

## Historical PostgreSQL 18.6 comparison

The following results and graph describe the PostgreSQL 18 generation (v0.8.0). They use different measurements from the PostgreSQL 19.0 benchmark above. On a physical 16-core machine, ppbl **loaded 9.56 million rows (about 8 GiB) and built six B-tree indexes in 4.05 seconds**. At 16 cores, ppbl delivered **10.2× the throughput of a single-core run**.

At the same 16-core budget, ppbl was **5.9× faster** than `pg_bulkload PARALLEL` and **6.7× faster** than `pg_fastload` with `NOT NULL`.

It was **15× faster** than `COPY` followed by index construction and **142× faster** than `COPY` into a table with indexes.

![8 GiB load throughput at 1, 2, 4, 8, and 16 cores. pg_parallel_bulkload reaches 2.36 million rows per second at 16 cores.](docs/benchmark-throughput-11.png)

*Throughput from load times. ppbl used precompressed input. For `pg_fastload`, ▲ has `NOT NULL` (serial); ○ has no `NOT NULL` and runs in parallel from 2 cores.*

<details>
<summary>PostgreSQL 18.6 benchmark conditions and results</summary>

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

[Historical benchmark procedures](bench/README.md)

</details>

Supported input and writer modes include `FUNCTION`, `TUPLE`, and `BUFFERED`. See the [usage guide](docs/usage.md) for mode requirements.

## Install v0.11.0 on PostgreSQL 19

Put the target server's `pg_config` on your PATH and install the [build dependencies](docs/usage.md#install-from-source). These commands work in Bash, Zsh, and Nushell.

```sh
make
sudo make install
```

Run `make deb` to build a Debian package. See [how to build and install the package](docs/usage.md#use-the-debian-package).

## Load your first CSV

Create `rows.csv` with two headerless lines, `1,alpha` and `2,beta`, then convert it to seekable Zstandard. If seekzstdsep is already installed, start with the second command.

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

Put `rows.csv.seek.zst` where the PostgreSQL server can read it. Run this SQL as a database administrator, replacing `INPUT` with that file's absolute path on the server.

```sql
CREATE EXTENSION ppbl;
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

- [Installation details, options, and multi-file input](docs/usage.md)
- [Docker Compose setup, regression tests, and benchmarks](docs/docker.md)

## Repository layout

- [loader/](loader/) contains the PostgreSQL module and SQL regression tests.
- [ring/](ring/) contains the worker ring and input, sorting, and recovery code.
- [docker/](docker/) contains the Docker configuration. [parity/](parity/) contains comparison tests, and [parallel/](parallel/) and [bench/](bench/) contain parallel-load tests and benchmarks.
- [debian/](debian/) contains the Debian packaging files.

## Reading the source

- [ppbl_load](loader/src/lib.rs) is the SQL entry point. [load.rs](loader/src/load.rs) handles loading, worker coordination, and the merge phase.
- The B-tree path goes from sampling and sorting through run creation and merging to page construction and subtree linking. [Sample keys](loader/src/sample.rs) · [sorted runs](loader/src/runs.rs) · [merge](loader/src/merge.rs) · [build pages](loader/src/btbuild.rs) · [link subtrees](loader/src/link.rs)

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
[pg_fastload]: https://github.com/yuansong/pg_fastload
