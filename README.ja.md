# pg_parallel_bulkload

`pg_parallel_bulkload`（ppbl）は、PostgreSQL 向けの並列バルクローダーです。

ppbl は [`pg_bulkload`][pg_bulkload] の入力形式やロードオプションとの互換性を保ちます。`DIRECT` ロードでは、読み込み、行の変換、テーブルへの書き込み、B-tree 索引の構築を複数の CPU コアで分担します。

PostgreSQL 19.0 で16物理コアを使い、ppbl は **956万行のロードと B-tree 索引6本の構築を4.615秒**で完了しました。入力は圧縮前の CSV で約8 GiB です。同じデータをロードした **1コアの ppbl（41.067秒）の約8.9倍**の速度でした。

ppbl と `COPY` にそれぞれ16物理コアを割り当てると、ppbl のロード速度は **索引ありの `COPY`（530.084秒）の約115倍**でした。ppbl は事前圧縮した入力、`COPY` は同じデータの平文 CSV を読みました。時間はいずれも3回の中央値です。

追加の16コア計測では、ppbl の中央値は6.104秒でした。同じ計測での ppbl の速度は、[`pg_fastload`][pg_fastload] v1.0.0（`NOT NULL` 制約ありで直列に切り替え）の **約4.6倍**、**`COPY` 後に索引を作る場合の約6.7倍**でした。

![PG19.0 のロード速度。ppbl は1コアの毎秒23万行から16コアの207万行に伸び、索引ありの COPY の115倍。別日の16コア計測では毎秒157万行で、pg_fastload の4.6倍、COPY 後に索引を作る方式の6.7倍。](docs/benchmark-throughput-pg19.png)

*実線は ppbl のコア数別の計測。16コアの青いひし形は、別日に `pg_fastload` と `COPY` 後の索引構築を比較した際の ppbl。速度は各3回の所要時間の中央値から算出し、倍率は同じ日の結果で比較。ppbl は事前圧縮済み入力、`pg_fastload` と `COPY` は平文 CSV を使用。*

<details>
<summary>測定条件と結果</summary>

| 測定データの条件 | 値 |
| --- | ---: |
| 入力CSVのレコード数 | 9,559,859 |
| 入力CSVの圧縮前サイズ | 約8 GiB |
| ロード前のテーブル | 空 |
| テーブルの列数 | 12 |
| B-tree索引数 | 6本（主キーを含む） |

| ロード方式 | 割当物理コア数 | 中央値（秒） | 100万行/秒 | 索引ありCOPY比 | 平均稼働コア数の中央値 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `COPY FROM`（索引あり） | 16 | 530.084 | 0.018 | 1.0× | 0.60 |
| ppbl `DIRECT` | 1 | 41.067 | 0.233 | 12.9× | 0.96 |
| ppbl `DIRECT` | 2 | 21.553 | 0.444 | 24.6× | 1.86 |
| ppbl `DIRECT` | 4 | 12.253 | 0.780 | 43.3× | 3.47 |
| ppbl `DIRECT` | 8 | 7.413 | 1.290 | 71.5× | 6.65 |
| ppbl `DIRECT` | 16 | 4.615 | 2.072 | 114.9× | 11.46 |

AMD Ryzen AI Max+ 395 で各方式を3回測定し、索引構築を含む所要時間の中央値を示しています。速度と倍率は丸める前の測定値から求めました。入力の前処理とロード後の検証は計測区間の外です。

PostgreSQL 19.0 のデータチェックサムを有効にし、`wal_level=minimal` に設定しました。ppbl は v0.11.0 の公開前ビルドを使いました。ロード処理のソースは公開版と同じです。入力には途中から展開できる seekable Zstandard 形式を使い、読み込みとマージのワーカー数を割当物理コア数に合わせました。`COPY` は16物理コアを割り当てて1文で実行しました。

平均稼働コア数はコンテナの CPU 使用時間を経過時間で割った値です。1.0 は計測中に1コアを使い続けた場合に相当します。全試行で行データと6本の索引を検証しました。`COPY` の3試行は484.170～601.363秒でした。

追加計測では、同じデータと表を使い、各方式に16物理コアを割り当てて3回ずつ測りました。下表の倍率は、この追加計測の ppbl を基準にしています。

| ロード方式 | 中央値（秒） | 100万行/秒 | ppbl の速度 ÷ 各方式の速度 | 平均稼働コア数の中央値 |
| --- | ---: | ---: | ---: | ---: |
| ppbl `DIRECT` | 6.104 | 1.566 | 1.0× | 9.42 |
| [`pg_fastload`][pg_fastload] v1.0.0（直列へ切替） | 27.819 | 0.344 | 4.6× | 0.72 |
| `COPY FROM` 後に索引6本を構築 | 41.098 | 0.233 | 6.7× | 1.06 |

[測定方法と各試行の結果](bench/README.md#postgresql-19-の測定方法) · [Docker で使える計測スクリプト](bench/README.md#現行の計測入口)

</details>

`FUNCTION`・`TUPLE`・`BUFFERED` を含む入出力モードに対応します。各モードの条件は[利用ガイド](docs/usage.ja.md)を参照してください。

## インストール

サーバーの PostgreSQL に合うリリースを選びます。

| PostgreSQL | ppbl のリリース |
| --- | --- |
| 19 | [v0.11.0](https://github.com/kazu/pg_parallel_bulkload/releases/tag/v0.11.0) |
| 18 | [v0.8.0](https://github.com/kazu/pg_parallel_bulkload/releases/tag/v0.8.0) |

Debian 12（amd64）では、リリースから `.deb` をダウンロードします。保存したディレクトリで、ファイル名に `./` を付けて `sudo apt install` に渡します。

現行版をソースからビルドする場合は、対象サーバーの `pg_config` を PATH に置き、[ビルド依存](docs/usage.ja.md#ソースからインストールする)を用意します。Bash、Zsh、Nushell で同じコマンドが使えます。

```sh
make
sudo make install
```

Debian パッケージは `make deb` で生成できます。[Debian パッケージの作り方と導入手順](docs/usage.ja.md#debian-パッケージを使う)

## 最初の CSV をロードする

ヘッダーのない2行の `rows.csv` を作ります。Bash と Zsh では次のコマンドを使います。

```sh
printf '1,alpha\n2,beta\n' > rows.csv
```

Nushell では次のように作成します。

```nu
"1,alpha\n2,beta\n" | save rows.csv
```

[`seekzstdsep`][seekzstdsep] で seekable Zstandard に変換します。導入済みなら2番目のコマンドから実行します。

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

- [詳しいインストール手順、対応するロード方式、複数ファイルの読み込み](docs/usage.ja.md)
- [Docker Composeでの起動・回帰試験・ベンチ](docs/docker.ja.md)

## 構成

- [loader/](loader/) にPostgreSQLモジュールとSQL回帰試験があります。
- [ring/](ring/) にワーカーへの受け渡しを行うリングと、入力・ソート・復旧の処理があります。
- [docker/](docker/) に Docker の定義、[parity/](parity/) に同等性試験、[parallel/](parallel/) と [bench/](bench/) に並列ロードの試験とベンチがあります。
- [debian/](debian/) に Debian パッケージの定義があります。

## ソースを読む起点

- [ppbl_load](loader/src/lib.rs) がSQLからの入口です。[load.rs](loader/src/load.rs) がロード、ワーカーの調整、マージの進行を担当します。
- B-tree索引は、キーのサンプリングとソート、ソート済みキー列の書き出しとマージ、ページ構築、部分木の連結の順に作ります。[サンプリング](loader/src/sample.rs) · [ソート済みキー列](loader/src/runs.rs) · [マージ](loader/src/merge.rs) · [ページ構築](loader/src/btbuild.rs) · [部分木の連結](loader/src/link.rs)

[pg_bulkload]: https://github.com/ossc-db/pg_bulkload
[pg_fastload]: https://github.com/yuansong/pg_fastload
[seekzstdsep]: https://github.com/kazu/seekzstdsep
