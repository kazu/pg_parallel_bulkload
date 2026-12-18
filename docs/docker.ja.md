# Dockerでの開発と検証

[English](docker.md) · [README](../README.ja.md)

## ビルドして起動する

Docker と Docker Compose を用意し、リポジトリのルートで実行します。コマンドは Bash、Zsh、Nushell で共通です。

```sh
make docker-up
```

PostgreSQL 18 と pg_bulkload のベースイメージを作り、その上に ppbl をビルドします。ppbl のイメージでは Rust の整形チェック、Clippy、リリースビルド、Rust テストを実行します。 [開発用 Dockerfile](../docker/parallel/Dockerfile)

## コンテナ内でロードを試す

```sh
docker compose -p ppbl -f docker/parallel/compose.yaml exec -u postgres db psql -X
```

`psql` でサンプル CSV を作り、イメージに含まれる seekzstdsep で変換してからロードします。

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

`psql` を終了して `make docker-down` でコンテナを停止します。次回の起動でもデータを使えます。

## 回帰試験とベンチ

リポジトリのルートから実行します。各コマンドはBashとNushellで共通で、PostgreSQLと試験はDocker内で動きます。

| 目的 | コマンド | 結果 |
|---|---|---|
| ゲート（ビルド、`loader/tests/*.sql`、`direct.sql` の pgb/ppbl 比較） | `bash parallel/run.sh` | `tmp/t4-results/probe/` |
| T2 の整合性検査 | `bash parallel/integrity.sh` | `tmp/t4-results/integrity/results.csv` |
| 強制終了と再起動の行列 | `PARITY_INDEX_BREAK=smgrwritev PARITY_INDEX_IGNORE=0 bash parallel/crash.sh` | `tmp/t4-results/crash-candidate/comparison.csv` |
| 段ベンチ（1・2・4・8・16 CPU、基準と交互） | `bash parallel/scale.sh`、基準の段は `bash parallel/pgb-stages.sh`、表は `nu parallel/stages.nu` | `tmp/t4-results/bench/<suite>/` |
| 単一ファイル・追記の段ベンチ | `bash parallel/merge-scale.sh <cpus> <workers> <stage> <merge-workers>...`、表は `nu parallel/summ-merge.nu` | 同上 |

[pg_bulkloadとの同等性検証](../parity/README.md) · [性能の計測手順](../bench/README.md)
