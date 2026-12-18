# インストールと使い方

[English](usage.md) · [README](../README.ja.md)

## ソースからインストールする

対象の PostgreSQL 18 と同じ版の開発ヘッダーと PGXS、libpq の開発ヘッダー、Git、GNU Make、C コンパイラ、Clang・libclang、rustup を用意します。Rust のバージョンは [rust-toolchain.toml](../rust-toolchain.toml) が指定します。Debian 用の開発パッケージは [Dockerfile](../docker/bench/Dockerfile) でも確認できます。

リポジトリのルートで実行します。コマンドは Bash、Zsh、Nushell で共通です。

```sh
make
sudo make install
```

PostgreSQL が複数ある場合は、両方のコマンドに同じ `PG_CONFIG` を指定します。以下は Debian の配置例です。

```sh
make PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config
sudo make install PG_CONFIG=/usr/lib/postgresql/18/bin/pg_config
```

`make` は固定版の pg_bulkload と ppbl をビルドします。`make install` は対象の PostgreSQL に実行ファイル、共有ライブラリ、拡張ファイルを配置します。パッケージング時は `DESTDIR` で一時配置先を指定できます。 [PostgreSQL の pg_config](https://www.postgresql.org/docs/18/app-pgconfig.html)

## Debian パッケージを使う

Docker、Docker Compose、Git、GNU Make を用意し、リポジトリのルートで `make deb` を実行します。生成物は `target/deb/` に置かれます。Debian 12 の amd64 で PostgreSQL 18 の PGDG パッケージを使う場合の導入例です。コマンドは Bash、Zsh、Nushell で共通です。

```sh
cd target/deb
sudo apt install ./postgresql-18-pg-parallel-bulkload_0.8.0-1_amd64.deb
```

パッケージには ppbl と対応する pg_bulkload が入り、`postgresql-18` に依存します。同じファイルを提供する `postgresql-18-pg-bulkload` パッケージとは同時に導入できません。インストール後、対象データベースで拡張を作成します。

## SQLからロードする

対象データベースの管理者として次を一度実行します。`CASCADE` は必要な `pg_bulkload` 拡張も作成します。

```sql
CREATE EXTENSION ppbl CASCADE;
```

DIRECTの例では、ヘッダーのない `rows.csv` に `1,alpha` と `2,beta` を1行ずつ書きます。seekzstdsepが未導入であればインストールし、変換したファイルをPostgreSQLサーバーのOSユーザーが読み取れる場所に置きます。コマンドはBashとNushellで共通です。

```sh
cargo install seekzstdsep --version 0.9.0 --locked
seekzstdsep convert -c 100000 -k rows.csv rows.csv.seek.zst
```

`INPUT` にPostgreSQLサーバー上の絶対パスを指定します。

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

`ppbl.load` はpg_bulkloadの制御ファイルと同じ `KEY=VALUE` を受け取り、ロード件数、エラー数、重複件数、所要時間を返します。

## pg_bulkloadのCLIから使う

pg_bulkload CLIの呼び出し先をppblに切り替えるには、対象データベースで [ppbl-swap.sql](../parity/ppbl-swap.sql) を適用します。同じデータベースで [ppbl-restore.sql](../parity/ppbl-restore.sql) を適用すると元の関数に戻ります。切り替えはそのデータベースのpg_bulkload CLI利用者全員に適用されます。

## オプション

INPUT、OUTPUT、TYPE、WRITER、FILTER、重複・制約・badfileの設定は [pg_bulkloadのオプション説明](https://ossc-db.github.io/pg_bulkload/pg_bulkload.html) を参照してください。追加したオプションの詳細は [options.rs](../loader/src/options.rs) にあります。

| オプション | デフォルト | 意味 |
|---|---|---|
| `PARALLEL_WORKERS` | マシンの CPU 数 | 読み込み・変換・配置を分担するワーカー数 N。`max_worker_processes` の空きが足りなければ、登録できた本数で動く（1 本も登録できなければエラー） |
| `MERGE_WORKERS` | `PARALLEL_WORKERS` | 索引構築のマージを分担するプロセス数 M。N より大きいと、その分のマージ専任プロセスが立つ。N と同じく、登録できた本数で動く |
| `SORT_BUFFER_BYTES` | `maintenance_work_mem` ÷ 索引数（最小 1 MiB） | `RUN_RECORDS` 未指定時の run の長さを決める予算。TOAST の索引の run はソートせず、このバイト数と、chunk_id が前より小さくなった所（2^32 − 1 を越えた所など）で区切る |
| `RUN_RECORDS` | ソート予算 ÷ 最大フレーム展開後サイズ のフレーム数ぶんの行 | 表の索引の run 1 本に入れる入力の行数。入力フレームの境界に切り上げる。メモリ使用量には entry とヒープ区間も含まれる |
| `RUN_DIR` | PostgreSQL の一時ファイルの場所（`temp_tablespaces` に従う `pgsql_tmp`） | run のファイルを置くディレクトリ（無ければ作る）。デフォルトの場所以外では、クラッシュで残った run を再起動が消さない |
| `RUN_COMPRESSION_LEVEL` | zstd のデフォルト（3） | run を圧縮する zstd のレベル。そのまま seekzstdsep に渡す |
| `RUN_REMOVE` | `MERGED` | run のディレクトリを消す時期。`MERGED` はマージが全部終わった直後、`END` はロードの終わり |
| `INDEX_EXTENT_BLOCKS` | 64 | 索引ページを一度に取るブロック数 |
| `SAMPLE_SEED` | 1 | キー範囲の標本の乱数 seed |
| `INDEX_STATS` | NO | YES で、段の LOG の後に、表の全索引について索引ごとの sort と run の書き出しの時間（全ワーカーの合計）を 1 行で出す |
| `BATCH_BYTES`, `QUEUE_DEPTH`, `EXTENT_BLOCKS`, `WORKER_AFFINITY` | 1 MiB, 4 × N, 128, NO | 読み込みの受け渡しとヒープ配置 |

## 複数のファイルをロードする

複数のseek.zstファイルを1回のロードで読むには、INPUTに絶対パスのglobを指定します（例 `INPUT=/path/on/server/part-*.csv.seek.zst`）。
`*`・`?`・`[` を 1 つも含まない INPUT は、今までどおりその 1 本を読む（ファイルが無ければ今までと同じ ERROR になる）。
含んでいても、そのパスにファイルがあるときは、今までどおりその 1 本だけを読む。
ファイルが無いときだけ glob として展開し、当たるファイルが 1 本も無ければ ERROR になる。`*`・`?`・`[...]` は、`.` で始まる名前とディレクトリには当たらない。
当たったファイルは、名前の中の数字を数として比べた順（`part-2` が `part-10` より前）に 1 本の入力としてつながり、ワーカーへ分けられる。
ロードの間は、当たるファイルを足したり消したり書き換えたりしない（ワーカーが同じ glob を展開し直すので、当たるファイルの数が変わると ERROR になる）。
LOGFILE・PARSE_BADFILE・DUPLICATE_BADFILE が glob に当たるときも ERROR になる。
pg_bulkload の CLI の `-i` で渡すときは、シェルが展開しないように引用符で囲む（例: `-i '/data/orders-*.csv.seek.zst'`。bash・zsh でも nushell でも同じ）。

当たるファイルはどれも、1 フレームのレコード数が同じでなければならない。
少なくてよいのは全体の最後のフレームだけなので、最後のファイル以外はレコード数をその倍数にする。
そろっていなければ ERROR になり、HINT に seekzstdsep で書き直すコマンドが出る。
入力は seekzstdsep の `convert` で、`-c` に 1 フレームのレコード数を指定し、`-k` で最後のフレーム以外をその数にそろえて作る（bash でも nushell でも同じコマンド）:

```sh
seekzstdsep convert -c 100000 -k part-1.csv part-1.csv.seek.zst
seekzstdsep convert -c 100000 -k part-2.csv part-2.csv.seek.zst
```

この2つをPostgreSQLサーバー上の同じディレクトリに置けば、`INPUT=/path/on/server/part-*.csv.seek.zst` で順に読み込めます。
glob の展開と件数の条件の詳細は、[`input_list`](../loader/src/options.rs) と [`glob_inputs`・`check_uniform`](../ring/src/frames/inputs.rs) の rustdoc にある。

## モードと運用上の条件

`TYPE=FUNCTION`・`TYPE=TUPLE` と `WRITER=BUFFERED` は、pg_bulkloadの直列経路を使います。pg_bulkloadのwriterがINCLUDE列を持つB-tree索引へマージする場合は、索引にルートページがあるか、一意索引で `DUPLICATE_ERRORS` が0より大きいと、ロードは行を読む前にエラーになります。BUFFEREDのロードは同じ表にDIRECTで実行できます。FUNCTION入力の場合は、対象のINCLUDE索引をロード前に外して後で作り直します。一意性をロード中も保証するには、INCLUDE列を持たない同等の一意索引を使います。

DIRECT の既定設定でも、直前の checkpoint より後に VACUUM などで切り詰められた表へのロードは、追記したヒープと TOAST のページを WAL に全ページで記録する。記録しないと、確定したロードの行がサーバの異常終了後の WAL 再生で消える。切り詰めの有無は checkpoint 以降の WAL を読んで調べ、追記したページがその WAL より少ないときは調べずに記録する。中断時の自動復旧を含む対応は作業中。
