# pg_parallel_bulkload

`pg_parallel_bulkload`（ppbl）v0.11.0 は、PostgreSQL 19 向けの並列バルクローダーです。

PostgreSQL 19 用のパッケージには ppbl が含まれ、上流の pg_bulkload を別途導入する必要はありません。

ppbl は [`pg_bulkload`][pg_bulkload] の `DIRECT` ロードを拡張し、データの読み込み、行の変換、テーブルへの書き込み、B-tree 索引の構築を複数の CPU コアで分担します。

## PostgreSQL 19.0 での実測

evo-x2 で、同じ9,559,859行（平文CSVで約8 GiB）を、B-tree索引6本を持つ空のテーブルへロードしました。PostgreSQL 19.0と開発版`479108bf`を使用し、データチェックサムを有効にして`wal_level=minimal`に設定しました。ppblの`DIRECT`ロードにはseekable Zstandard入力を使い、読み込み・マージのワーカー数をそれぞれ割り当てた物理コア数に合わせました。COPYには平文CSVを使い、16物理コアを割り当てて1文でロードしました。

| ローダー | 割当物理コア | ロード時間の中央値 | 平均稼働コア数の中央値 |
| --- | ---: | ---: | ---: |
| ppbl `DIRECT` | 1 | 41.067秒 | 0.96 |
| ppbl `DIRECT` | 2 | 21.553秒 | 1.86 |
| ppbl `DIRECT` | 4 | 12.253秒 | 3.47 |
| ppbl `DIRECT` | 8 | 7.413秒 | 6.65 |
| ppbl `DIRECT` | 16 | 4.615秒 | 11.46 |
| COPY | 16 | 530.084秒 | 0.60 |

各条件を3回測定しました。ロード時間はSQL呼び出しの経過時間で、入力の前処理とロード後の検証を含みません。平均稼働コア数は各試行のcgroup CPU使用秒数をその試行の経過秒数で割った値です。全試行で行データと6本の索引を検証しました。COPYの3試行は484.170～601.363秒でした。この条件では、16コアのppblの中央値はCOPYの中央値の約115分の1です。

## PostgreSQL 18.6 の過去の比較

以下の結果と図は PostgreSQL 18 世代（v0.8.0）の測定で、上の PostgreSQL 19.0 の実測とは別のものです。物理16コアの環境では、ppbl は956万行（約8 GiB）のロードとB-tree索引6本の構築を **4.05秒** で完了しました。ロード速度は1コア時の **10.2倍** です。

同じ16コアで比べると、ppbl のロード速度は `pg_bulkload PARALLEL` の **5.9倍**、`pg_fastload`（`NOT NULL` あり）の **6.7倍**でした。

`COPY` 後に索引を作る場合の **15倍**、索引ありの `COPY` の **142倍**でした。

![8 GiBのCSVを1・2・4・8・16コアでロードしたときの速度。pg_parallel_bulkloadは16コアで毎秒236万行に達します。](docs/benchmark-throughput-11.png)

*ロード時間から算出した速度。ppblは事前圧縮済み入力を使用。`pg_fastload` は ▲ `NOT NULL` あり（直列）、○ なしは2コアから並列。*

<details>
<summary>PostgreSQL 18.6 の測定条件と結果</summary>

| 測定データの条件 | 値 |
| --- | ---: |
| 入力CSVのレコード数 | 9,559,859 |
| 入力CSVの圧縮前サイズ | 約8 GiB |
| ロード前のテーブル | 空 |
| テーブルの列数 | 12 |
| B-tree索引数 | 6本（主キーを含む） |

| ロード方式 | CPUの使用上限（コア相当） | 中央値（秒） | 100万行/秒 | 索引ありCOPY比 |
| --- | ---: | ---: | ---: | ---: |
| COPY FROM（索引あり） | 16 | 576.32 | 0.017 | 1.0× |
| COPY FROM ＋ CREATE INDEX | 16 | 60.69 | 0.158 | 9.5× |
| [pg_bulkload] DIRECT | 16 | 40.20 | 0.238 | 14.3× |
| [pg_bulkload] PARALLEL | 16 | 23.69 | 0.404 | 24.3× |
| [pg_fastload] v1.0.0（直列へ切替） | 16 | 27.11 | 0.353 | 21.3× |
| pg_parallel_bulkload | 1 | 41.17 | 0.232 | 14.0× |
| pg_parallel_bulkload | 2 | 23.09 | 0.414 | 25.0× |
| pg_parallel_bulkload | 4 | 12.98 | 0.737 | 44.4× |
| pg_parallel_bulkload | 8 | 6.66 | 1.435 | 86.5× |
| pg_parallel_bulkload | 16 | 4.05 | 2.362 | 142.4× |

AMD Ryzen AI Max+ 395 で各方式を3回測定し、索引構築を含む所要時間の中央値を示しています。

[過去のベンチマーク手順](bench/README.md)

</details>

`FUNCTION`・`TUPLE`・`BUFFERED` を含む入出力モードに対応します。各モードの条件は[利用ガイド](docs/usage.ja.md)を参照してください。

## PostgreSQL 19 に v0.11.0 をインストールする

対象サーバーの `pg_config` を PATH に置き、[ビルド依存](docs/usage.ja.md#ソースからインストールする)を用意します。Bash、Zsh、Nushell で同じコマンドが使えます。

```sh
make
sudo make install
```

Debian パッケージは `make deb` で生成できます。[Debian パッケージの作り方と導入手順](docs/usage.ja.md#debian-パッケージを使う)

## 最初の CSV をロードする

ヘッダーのない `rows.csv` に `1,alpha` と `2,beta` を1行ずつ書き、seekable Zstandard に変換します。seekzstdsep を導入済みなら2番目のコマンドから実行します。

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

`rows.csv.seek.zst` を PostgreSQL サーバーが読める場所に置きます。管理者として次の SQL を実行し、`INPUT` をサーバー上のファイルの絶対パスに置き換えます。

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

ロード結果は 2 行、解析エラー 0 件です。最後のクエリで `1, alpha` と `2, beta` を確認できます。

## ドキュメント

- [インストールの詳細、オプション、複数ファイル入力](docs/usage.ja.md)
- [Docker Composeでの起動・回帰試験・ベンチ](docs/docker.ja.md)

## 構成

- [loader/](loader/) にPostgreSQLモジュールとSQL回帰試験があります。
- [ring/](ring/) にワーカーへの受け渡しを行うリングと、入力・ソート・復旧の処理があります。
- [docker/](docker/) に Docker の定義、[parity/](parity/) に同等性試験、[parallel/](parallel/) と [bench/](bench/) に並列ロードの試験とベンチがあります。
- [debian/](debian/) に Debian パッケージの定義があります。

## ソースを読む起点

- [ppbl_load](loader/src/lib.rs) がSQLからの入口です。[load.rs](loader/src/load.rs) がロード、ワーカーの調整、マージの進行を担当します。
- B-tree索引は、サンプリング・ソート、runの書き出し・マージ、ページ構築、部分木の連結の順に作ります。[サンプリング](loader/src/sample.rs) · [run](loader/src/runs.rs) · [マージ](loader/src/merge.rs) · [ページ構築](loader/src/btbuild.rs) · [部分木の連結](loader/src/link.rs)

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
[pg_fastload]: https://github.com/yuansong/pg_fastload
