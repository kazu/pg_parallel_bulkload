# Install and use ppbl

[日本語](usage.ja.md) · [README](../README.md)

## Install from source

Install the PostgreSQL 18 development headers and PGXS matching the target server, the libpq development headers, Git, GNU Make, a C compiler, Clang and libclang, and rustup. [rust-toolchain.toml](../rust-toolchain.toml) selects the Rust version. See the [Dockerfile](../docker/bench/Dockerfile) for the Debian build dependencies.

Run these commands from the repository root in Bash, Zsh, or Nushell.

```sh
make
sudo make install
```

If you have multiple PostgreSQL installations, pass the same `PG_CONFIG` to both commands. On Debian, use the path below.

```sh
make PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config
sudo make install PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config
```

`make` builds ppbl and the pinned pg_bulkload. `make install` puts the executables, shared libraries, and extension files in the target PostgreSQL installation. Packagers can stage the files under `DESTDIR`. [PostgreSQL pg_config documentation](https://www.postgresql.org/docs/18/app-pgconfig.html)

## Use the Debian package

Install Docker, Docker Compose, Git, and GNU Make and run `make deb` from the repository root. The package appears in `target/deb/`. The following installation example uses Debian 12 amd64 with PostgreSQL 18 from PGDG. These commands work in Bash, Zsh, and Nushell.

```sh
cd target/deb
sudo apt install ./postgresql-18-pg-parallel-bulkload_0.8.0-1_amd64.deb
```

The package includes ppbl and its matching pg_bulkload and depends on `postgresql-18`. It conflicts with `postgresql-18-pg-bulkload`, which installs some of the same files. Create the extension in the target database after installing the package.

## Load from SQL

Run this once in the target database as an administrator. `CASCADE` also creates the required `pg_bulkload` extension.

```sql
CREATE EXTENSION ppbl CASCADE;
```

For a DIRECT load, create `rows.csv` with two headerless rows, `1,alpha` and `2,beta`. Install seekzstdsep if it is missing, then convert the file and place the output where the PostgreSQL server's OS user can read it. These commands work in Bash and Nushell.

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

Replace `INPUT` with the file's absolute path on the PostgreSQL server.

```sql
CREATE TABLE import_rows (
    id bigint PRIMARY KEY,
    label text NOT NULL
);

SELECT * FROM ppbl.load(ARRAY[
    'INPUT=/path/on/server/rows.csv.seek.zst',
    'OUTPUT=import_rows',
    'TYPE=CSV',
    'WRITER=DIRECT',
    'PARALLEL_WORKERS=4'
]);
```

`ppbl.load` accepts the same `KEY=VALUE` options as a pg_bulkload control file and returns row, error, and duplicate counts along with timing information.

## Use the pg_bulkload CLI

Apply [ppbl-swap.sql](../parity/ppbl-swap.sql) in the target database to route pg_bulkload CLI calls to ppbl. Apply [ppbl-restore.sql](../parity/ppbl-restore.sql) in that database to restore the original function. The switch applies to all pg_bulkload CLI users of that database.

## Options

See the [pg_bulkload options](https://ossc-db.github.io/pg_bulkload/pg_bulkload.html) for INPUT, OUTPUT, TYPE, WRITER, FILTER, constraints, duplicates, and bad files. See [options.rs](../loader/src/options.rs) for details on the additional options.

| Option | Default | Purpose |
|---|---|---|
| `PARALLEL_WORKERS` | Number of CPUs | Workers for reading, conversion, and placement. PostgreSQL's `max_worker_processes` can limit the number that starts. A load fails if it cannot start any. |
| `MERGE_WORKERS` | `PARALLEL_WORKERS` | Workers for merging index entries. A value above `PARALLEL_WORKERS` requests dedicated merge workers, subject to PostgreSQL's worker limit. |
| `SORT_BUFFER_BYTES` | `maintenance_work_mem` divided by the index count, at least 1 MiB | Determines the run size when `RUN_RECORDS` is unset. TOAST index runs use this byte limit and also split when the chunk ID decreases. |
| `RUN_RECORDS` | Derived from the sort budget and maximum uncompressed frame size | Input rows per sorted run. Runs align to input frame boundaries. Memory use includes entries and heap extents. |
| `RUN_DIR` | PostgreSQL temporary-file directory | Directory for run files. Startup recovery cleans up runs in the default location. |
| `RUN_COMPRESSION_LEVEL` | 3 | Zstandard compression level passed to seekzstdsep for runs. |
| `RUN_REMOVE` | `MERGED` | Remove the run directory after merging (`MERGED`) or at the end of the load (`END`). |
| `INDEX_EXTENT_BLOCKS` | 64 | Index pages allocated at a time. |
| `SAMPLE_SEED` | 1 | Seed for key-range sampling. |
| `INDEX_STATS` | NO | Log per-index sorting and run-writing times summed over the workers. |
| `BATCH_BYTES`, `QUEUE_DEPTH`, `EXTENT_BLOCKS`, `WORKER_AFFINITY` | 1 MiB, 4 × workers, 128, NO | Control input handoff and heap placement. |

## Load multiple files

Set INPUT to an absolute glob such as `INPUT=/path/on/server/part-*.csv.seek.zst`. An existing path is used as a single file. Otherwise, a glob is expanded and an empty match is an error. Hidden names and directories are skipped. Digit sequences sort numerically, so `part-2` comes before `part-10`. Quote the pattern when passing it to the CLI. Keep the matching files stable for the duration of the load, and place logs and bad files outside the match.

Use the same record count per frame in all files. A short frame is allowed only at the end of the combined input, so every earlier file must contain an exact multiple of the frame's record count. In Bash or Nushell, prepare the input with the same `-c` value and use `-k` to fill frames.

```sh
seekzstdsep convert -c 100000 -k part-1.csv part-1.csv.seek.zst
seekzstdsep convert -c 100000 -k part-2.csv part-2.csv.seek.zst
```

The code documents the matching and frame checks. [Input list](../loader/src/options.rs) · [Glob expansion and frame validation](../ring/src/frames/inputs.rs)

## Mode and operational requirements

`TYPE=FUNCTION`, `TYPE=TUPLE` and `WRITER=BUFFERED` use the pg_bulkload serial path. When that writer would merge into a B-tree index with INCLUDE columns, ppbl rejects the load before reading input if the index has a root page or if it is unique and `DUPLICATE_ERRORS` is greater than zero. For BUFFERED loads, use DIRECT on the same table. For FUNCTION input, remove and rebuild the affected INCLUDE index. If it enforces uniqueness, keep an equivalent unique index without INCLUDE columns during the load.

On a table truncated after the last checkpoint, a DIRECT load with default settings records appended heap and TOAST pages as full pages in WAL. This protects committed rows during WAL replay after a crash. The loader checks WAL since the checkpoint for a truncation and writes the full pages immediately when the appended pages are cheaper to log than scanning that WAL. Automatic recovery after an interrupted load is in development.
