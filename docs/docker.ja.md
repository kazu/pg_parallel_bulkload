# Dockerでの開発と検証

[English](docker.md) · [README](../README.ja.md)

## ビルドして起動する

Docker と Docker Compose を用意し、リポジトリのルートで実行します。コマンドは Bash、Zsh、Nushell で共通です。

```sh
make docker-up
```

PostgreSQL 19.0 のイメージ上で ppbl をビルドします。イメージのビルド時に Rust の整形チェック、Clippy、リリースビルド、Rust テストを実行します。[開発用 Dockerfile](../docker/parallel/Dockerfile)

## コンテナ内でロードを試す

```sh
docker compose -p ppbl -f docker/parallel/compose.yaml exec -u postgres db psql -X
```

`psql` でサンプル CSV を作り、イメージに含まれる seekzstdsep で変換してからロードします。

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

`psql` を終了して `make docker-down` でコンテナを停止します。次回の起動でもデータを使えます。

## 回帰試験

[PostgreSQL 19 のロード回帰](../parallel/pg19-regression.sh) は DIRECT・BUFFERED、FILTER、索引、再起動後のデータを確認します。リポジトリのルートから Bash、Zsh、Nushell のいずれかで実行します。

```sh
docker build -f docker/parallel/Dockerfile --target final -t ppbl-pg19:local .
env PPBL_GATE_IMAGE=ppbl-pg19:local bash parallel/pg19-regression.sh
```

[パッケージのスモーク試験](../docker/package/check-smoke.sh) は、新規 PostgreSQL 19 コンテナへの ppbl 導入、DIRECT ロードと索引、初期化時の fast shutdown 後の再起動を確認します。専用 Compose プロジェクトで次を順番に実行します。

```sh
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml down -v
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml build smoke
docker compose -p ppbl-package-smoke -f docker/package/compose.yaml up -d --no-build --wait smoke
env PPBL_PACKAGE_PROJECT=ppbl-package-smoke bash docker/package/check-smoke.sh
```

[pg_bulkloadとの同等性検証](../parity/README.md) · [性能の計測手順](../bench/README.md)
