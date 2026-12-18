# Develop and test with Docker

[日本語](docker.ja.md) · [README](../README.md)

## Build and start

Install Docker and Docker Compose, then run this command from the repository root in Bash, Zsh, or Nushell.

```sh
make docker-up
```

This builds a base image with PostgreSQL 18 and pg_bulkload and then builds ppbl on top of it. The ppbl image build runs Rust formatting checks, Clippy, a release build, and Rust tests. [Development Dockerfile](../docker/parallel/Dockerfile)

## Try a load in the container

```sh
docker compose -p ppbl -f docker/parallel/compose.yaml exec -u postgres db psql -X
```

Create a sample CSV in `psql`, convert it with seekzstdsep from the image, and load it into PostgreSQL.

```sql
CREATE EXTENSION ppbl CASCADE;
CREATE TABLE import_rows (id bigint PRIMARY KEY, label text NOT NULL);
COPY (VALUES (1, 'alpha'), (2, 'beta')) TO '/tmp/ppbl-rows.csv' CSV;
\! cd /tmp && seekzstdsep convert -c 100000 -k ppbl-rows.csv ppbl-rows.csv.seek.zst

SELECT count, parse_errors FROM ppbl.load(ARRAY[
    'INPUT=/tmp/ppbl-rows.csv.seek.zst',
    'OUTPUT=import_rows',
    'TYPE=CSV',
    'WRITER=DIRECT',
    'PARALLEL_WORKERS=4'
]);
```

Exit `psql` and run `make docker-down` to stop the container. Its data is available the next time you start it.

## Regression tests and benchmarks

Run the commands from the source root in Bash or Nushell. PostgreSQL and the tests run inside Docker.

| Task | Entry point | Results |
|---|---|---|
| Build, SQL regression tests, and comparison with pg_bulkload | `bash parallel/run.sh` | `tmp/t4-results/probe/` |
| Data integrity checks | `bash parallel/integrity.sh` | `tmp/t4-results/integrity/results.csv` |
| Forced shutdown and restart matrix | `parallel/crash.sh` with `PARITY_INDEX_BREAK=smgrwritev` and `PARITY_INDEX_IGNORE=0` | `tmp/t4-results/crash-candidate/comparison.csv` |
| Stage benchmarks at 1, 2, 4, 8, and 16 CPUs | `parallel/scale.sh`, `parallel/pgb-stages.sh`, `parallel/stages.nu` | `tmp/t4-results/bench/` |
| Single-file and append benchmarks | `parallel/merge-scale.sh` and `parallel/summ-merge.nu` | `tmp/t4-results/bench/` |

[Comparison and integrity tests](../parity/README.md) · [Benchmark procedures](../bench/README.md)
