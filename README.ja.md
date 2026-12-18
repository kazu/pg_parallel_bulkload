# pg_parallel_bulkload

`pg_parallel_bulkload` は、PostgreSQL 18 向けの `pg_bulkload` 互換のバルクローダーです。`FUNCTION`・`TUPLE`・`BUFFERED` を含む入力・書き込みモードをサポートします。各モードの利用条件は利用ガイドに記載しています。

`DIRECT` ロードでは、入力処理、行の変換、ヒープへの書き込み、B-tree 索引の構築をワーカープロセスで分担します。ワーカー数を増やすことで、より多くのCPUコアを使ってロードを高速化できます。速度の伸びは入力、索引、ストレージによって変わります。

実測では、9,559,859行をB-tree索引6本の空テーブルへロードする時間が、**1コアで41.17秒、16コアで4.05秒**でした。PostgreSQL 18.6上の開発版（`1c9863ad`）で、同じseekable Zstandard入力を使用しました。読み込み・マージのワーカー数をそれぞれコア数に合わせ、各3回のロード全体の時間の中央値を示しています。

## PostgreSQL 18 にインストールする

対象サーバーの `pg_config` を PATH に置き、[ビルド依存](docs/usage.ja.md#ソースからインストールする)を用意します。Bash、Zsh、Nushell で同じコマンドが使えます。

```sh
make
sudo make install
```

Debian パッケージは `make deb` で生成できます。[Debian パッケージの作り方と導入手順](docs/usage.ja.md#debian-パッケージを使う)

## 最初の CSV をロードする

`rows.csv` に `1,alpha` と `2,beta` をヘッダーなしで 1 行ずつ書き、seekable Zstandard に変換します。seekzstdsep が導入済みなら 2 行目から実行します。コマンドは Bash、Zsh、Nushell で共通です。

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

変換したファイルを PostgreSQL サーバーが読める場所に置きます。対象データベースで管理者として次の SQL を実行し、`INPUT` をサーバー上の絶対パスに置き換えます。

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

結果はロード 2 行、解析エラー 0 件です。

## ドキュメント

- [インストールの詳細、pg_bulkload CLI連携、オプション、複数ファイル入力](docs/usage.ja.md)
- [Docker Composeでの起動・回帰試験・ベンチ](docs/docker.ja.md)

## 構成

- [loader/](loader/) にPostgreSQLモジュールとSQL回帰試験があります。
- [ring/](ring/) にワーカーへの受け渡しを行うリングと、入力・ソート・復旧の処理があります。
- [libpgbulkload/](libpgbulkload/) と [vendor/pg_bulkload/](vendor/pg_bulkload) は、ローダーが利用するpg_bulkloadライブラリを提供します。
- [docker/](docker/) に Docker の定義、[parity/](parity/) に同等性試験、[parallel/](parallel/) と [bench/](bench/) に並列ロードの試験とベンチがあります。
- [debian/](debian/) に Debian パッケージの定義があります。

## ソースを読む起点

- [ppbl_load](loader/src/lib.rs) がSQLからの入口です。[load.rs](loader/src/load.rs) がロード、ワーカーの調整、マージの進行を担当します。
- B-tree索引は、サンプリング・ソート、runの書き出し・マージ、ページ構築、部分木の連結の順に作ります。[サンプリング](loader/src/sample.rs) · [run](loader/src/runs.rs) · [マージ](loader/src/merge.rs) · [ページ構築](loader/src/btbuild.rs) · [部分木の連結](loader/src/link.rs)
