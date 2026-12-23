# pg_parallel_bulkload

`pg_parallel_bulkload` (ppbl) is a parallel bulk loader for PostgreSQL.

ppbl supports [`pg_bulkload`][pg_bulkload] input formats and load options. For `DIRECT` loads, it distributes input reading, row conversion, table writes, and B-tree index construction across CPU cores.

On PostgreSQL 19.0 with 16 physical cores, ppbl **loaded 9.56 million rows and built six B-tree indexes in 4.615 seconds**. The input was about 8 GiB of CSV before compression. That is **about 8.9× the throughput of ppbl on one core (41.067 seconds)** for the same load.

We allocated 16 physical cores to ppbl and to `COPY`. ppbl delivered **about 115× the throughput of `COPY` into the indexed table (530.084 seconds)**. ppbl read precompressed input, and `COPY` read the same data as plain CSV. Each time is the median of three runs.

In the additional 16-core runs, ppbl took 6.104 seconds at the median. It delivered **about 4.6× the throughput of [`pg_fastload`][pg_fastload] v1.0.0** with `NOT NULL` constraints, which triggered serial fallback, and **about 6.7× the throughput of `COPY` followed by index construction**.

![PostgreSQL 19.0 load throughput. ppbl rises from 230,000 rows per second on one core to 2.07 million on 16 cores, 115 times the throughput of indexed COPY. In a separate 16-core test, ppbl reaches 1.57 million rows per second, 4.6 times pg_fastload and 6.7 times COPY followed by index construction.](docs/benchmark-throughput-pg19.png)

*The solid line shows ppbl’s core-scaling runs. The blue diamond marks the separate 16-core ppbl rerun used to compare `pg_fastload` and `COPY` followed by index construction. Throughput uses the median of three runs, with speedups calculated from results measured on the same day. ppbl used precompressed input. `pg_fastload` and `COPY` used plain CSV.*

<details>
<summary>Benchmark conditions and results</summary>

| Benchmark data | Value |
| --- | ---: |
| Records in the input CSV | 9,559,859 |
| Input CSV size before compression | About 8 GiB |
| Target table before loading | Empty |
| Target table columns | 12 |
| B-tree indexes | 6, including the primary key |

| Load method | Allocated physical cores | Median time (s) | Million rows/s | vs. indexed COPY | Median average busy cores |
| --- | ---: | ---: | ---: | ---: | ---: |
| `COPY FROM` (indexes in place) | 16 | 530.084 | 0.018 | 1.0× | 0.60 |
| ppbl `DIRECT` | 1 | 41.067 | 0.233 | 12.9× | 0.96 |
| ppbl `DIRECT` | 2 | 21.553 | 0.444 | 24.6× | 1.86 |
| ppbl `DIRECT` | 4 | 12.253 | 0.780 | 43.3× | 3.47 |
| ppbl `DIRECT` | 8 | 7.413 | 1.290 | 71.5× | 6.65 |
| ppbl `DIRECT` | 16 | 4.615 | 2.072 | 114.9× | 11.46 |

Each method was measured three times on an AMD Ryzen AI Max+ 395. The table shows median load times including index construction. Throughput and ratios use the unrounded measurements. Input preparation and post-load validation took place outside the timed interval.

PostgreSQL 19.0 ran with data checksums enabled and `wal_level=minimal`. The benchmark used a pre-release build of ppbl with the same loader source as v0.11.0. ppbl used seekable Zstandard input, which can be decoded starting partway through the file. Its read and merge worker counts each matched the allocated physical core count. `COPY` ran in a single statement with 16 physical cores allocated.

Average busy cores is the container's CPU time divided by elapsed time, so 1.0 corresponds to one core busy throughout the run. Row data and all six indexes passed validation in every trial. The three `COPY` runs ranged from 484.170 to 601.363 seconds.

The additional comparison used the same data and table definition. Each method ran three times with 16 physical cores allocated. The ratios below use ppbl from this series as the reference.

| Load method | Median time (s) | Million rows/s | ppbl throughput / this method | Median average busy cores |
| --- | ---: | ---: | ---: | ---: |
| ppbl `DIRECT` | 6.104 | 1.566 | 1.0× | 9.42 |
| [`pg_fastload`][pg_fastload] v1.0.0 (serial fallback) | 27.819 | 0.344 | 4.6× | 0.72 |
| `COPY FROM`, then build all six indexes | 41.098 | 0.233 | 6.7× | 1.06 |

[Measurement method and individual trial results (Japanese)](bench/README.md#postgresql-19-の測定方法) · [Benchmark scripts for Docker (Japanese)](bench/README.md#現行の計測入口)

</details>

Supported input and writer modes include `FUNCTION`, `TUPLE`, and `BUFFERED`. See the [usage guide](docs/usage.md) for mode requirements.

## Install

Choose the release that matches your server's PostgreSQL version.

| PostgreSQL | ppbl release |
| --- | --- |
| 19 | [v0.11.0](https://github.com/kazu/pg_parallel_bulkload/releases/tag/v0.11.0) |
| 18 | [v0.8.0](https://github.com/kazu/pg_parallel_bulkload/releases/tag/v0.8.0) |

On Debian 12 (amd64), download the `.deb` from the release page. In the download directory, pass the filename with a leading `./` to `sudo apt install`.

To build the current version from source, put the target server's `pg_config` on your PATH and install the [build dependencies](docs/usage.md#install-from-source). These commands work in Bash, Zsh, and Nushell.

```sh
make
sudo make install
```

Run `make deb` to build a Debian package. See [how to build and install the package](docs/usage.md#use-the-debian-package).

## Load your first CSV

Create a two-line `rows.csv` with no header. In Bash or Zsh, run the following command.

```sh
printf '1,alpha\n2,beta\n' > rows.csv
```

In Nushell, run the following command.

```nu
"1,alpha\n2,beta\n" | save rows.csv
```

Use [`seekzstdsep`][seekzstdsep] to convert the file to seekable Zstandard. If you already have the tool, start with the second command.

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

- [Installation details, supported load modes, and loading multiple files](docs/usage.md)
- [Docker Compose setup, regression tests, and benchmarks](docs/docker.md)

## Repository layout

- [loader/](loader/) contains the PostgreSQL module and SQL regression tests.
- [ring/](ring/) contains the worker ring and input, sorting, and recovery code.
- [docker/](docker/) contains the Docker configuration. [parity/](parity/) contains comparison tests, and [parallel/](parallel/) and [bench/](bench/) contain parallel-load tests and benchmarks.
- [debian/](debian/) contains the Debian packaging files.

## Reading the source

- [ppbl_load](loader/src/lib.rs) is the SQL entry point. [load.rs](loader/src/load.rs) handles loading, worker coordination, and the merge phase.
- B-tree construction samples and sorts keys, writes and merges sorted batches, builds pages, and links subtrees. [Sample keys](loader/src/sample.rs) · [Write sorted batches](loader/src/runs.rs) · [Merge](loader/src/merge.rs) · [Build pages](loader/src/btbuild.rs) · [Link subtrees](loader/src/link.rs)

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
[pg_fastload]: https://github.com/yuansong/pg_fastload
[seekzstdsep]: https://github.com/kazu/seekzstdsep
