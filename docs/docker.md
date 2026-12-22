# Develop and test with Docker

[日本語](docker.ja.md) · [README](../README.md)

## Build and start

Install Docker and Docker Compose, then run this command from the repository root in Bash, Zsh, or Nushell.

```sh
make docker-up
```

This builds ppbl on the PostgreSQL 19.0 image. The image build runs Rust formatting checks, Clippy, a release build, and Rust tests. [Development Dockerfile](../docker/parallel/Dockerfile)

## Try a load in the container

```sh
docker compose -p ppbl -f docker/parallel/compose.yaml exec -u postgres db psql -X
```

Create a sample CSV in `psql`, convert it with seekzstdsep from the image, and load it into PostgreSQL.

```sql
CREATE EXTENSION ppbl;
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

## Regression tests

The [PostgreSQL 19 load regression](../parallel/pg19-regression.sh) checks DIRECT and BUFFERED loads, FILTER, indexes, and data after restart. Run these commands from the repository root in Bash, Zsh, or Nushell.

```sh
docker build -f docker/parallel/Dockerfile --target final -t ppbl-pg19:local .
env PPBL_GATE_IMAGE=ppbl-pg19:local bash parallel/pg19-regression.sh
```

The [package smoke check](../docker/package/check-smoke.sh) installs ppbl in a fresh PostgreSQL 19 container and checks a DIRECT load, its index, and restart after the init container's fast shutdown. Use a dedicated Compose project and run these commands in order.

```sh
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml down -v
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml build smoke
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml up -d --no-build --wait smoke
env PPBL_PACKAGE_PROJECT=ppbl-package-smoke bash docker/package/check-smoke.sh
```

[Comparison and integrity tests](../parity/README.md) · [Benchmark procedures](../bench/README.md)
