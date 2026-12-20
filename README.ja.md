# pg_parallel_bulkload

`pg_parallel_bulkload` は、PostgreSQL 18 向けの [`pg_bulkload`][pg_bulkload] 互換の並列バルクローダーです。`FUNCTION`・`TUPLE`・`BUFFERED` を含む入力・書き込みモードをサポートします。各モードの利用条件は利用ガイドに記載しています。

`DIRECT` ロードでは、入力処理、行の変換、ヒープへの書き込み、B-tree 索引の構築をワーカープロセスで分担します。ワーカー数を増やすことで、より多くのCPUコアを使ってロードを高速化できます。速度の伸びは入力、索引、ストレージによって変わります。

## ベンチマーク

このベンチマークでは、`pg_parallel_bulkload` は16コアで **9,559,859行を4.05秒**でロードしました。1コア時の **10.2倍**、`pg_bulkload` の `PARALLEL` モードの **5.9倍**のスループットです。

| 測定データの条件 | 値 |
| --- | ---: |
| 入力CSVのレコード数 | 9,559,859 |
| 入力CSVの圧縮前サイズ | 約8 GiB |
| ロード前のテーブル | 空 |
| テーブルの列数 | 12 |
| B-tree索引数 | 6本（主キーを含む） |

![8 GiBのCSVを1・2・4・8・16コアでロードしたときの速度。pg_parallel_bulkloadは16コアで毎秒236万行に達します。](docs/benchmark-throughput-04.png)

*横軸はコア数が倍になるごとに等間隔です。点線は実測点を結んでいます。横の破線は16コアの実測値を基準とし、`pg_bulkload PARALLEL` は2コア以上に表示しています。*

| ロード方式 | CPUの使用上限（コア相当） | 中央値（秒） | 100万行/秒 | 索引ありCOPY比 |
| --- | ---: | ---: | ---: | ---: |
| COPY FROM（索引あり） | 16 | 576.32 | 0.017 | 1.0× |
| COPY FROM ＋ CREATE INDEX | 16 | 60.69 | 0.158 | 9.5× |
| [pg_bulkload] DIRECT | 16 | 40.20 | 0.238 | 14.3× |
| [pg_bulkload] PARALLEL | 16 | 23.69 | 0.404 | 24.3× |
| [pg_bulkload]（過去の計測） | 8 | 44.99 | 0.212 | 12.8× |
| [pg_bulkload]（過去の計測） | 16 | 41.20 | 0.232 | 14.0× |
| pg_parallel_bulkload | 1 | 41.17 | 0.232 | 14.0× |
| pg_parallel_bulkload | 2 | 23.09 | 0.414 | 25.0× |
| pg_parallel_bulkload | 4 | 12.98 | 0.737 | 44.4× |
| pg_parallel_bulkload | 8 | 6.66 | 1.435 | 86.5× |
| pg_parallel_bulkload | 16 | 4.05 | 2.362 | 142.4× |

測定にはAMD Ryzen AI Max+ 395を使いました。時間は索引構築を含む3回の中央値です。COPYとppblの計測にはPostgreSQL 18.6を使いました。

同じ入力行と表定義を使って、方式ごとに計測しました。COPYと `pg_bulkload` は平文CSVを読み込みました。`pg_bulkload` の両条件は `WRITER=DIRECT` で、DIRECTは `MULTI_PROCESS=NO`、PARALLELは `MULTI_PROCESS=YES` で計測しました。`pg_parallel_bulkload` では事前にseekable Zstandardへ変換し、ロードとマージのワーカー数をそれぞれコア数に合わせました。ppblの2コアと4コアは以前の開発版での実測値です。pg_bulkloadの過去の計測も同じ入力を使用しています。writer設定は未確認です。

[Dockerでのベンチマーク手順](docs/docker.ja.md#回帰試験とベンチ)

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

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
