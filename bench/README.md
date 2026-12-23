# ロード性能を測る

ロード時間と CPU 使用量を Docker Compose 内で測ります。README に載せた PostgreSQL 19.0 の結果は下の表で確認できます。手元で方式やコア数を変えて測る場合は[計測スクリプト](#現行の計測入口)を使います。

## PostgreSQL 19 の測定方法

[README の PostgreSQL 19.0 のコア数別の結果](../README.ja.md)は、次の条件で測ったロード時間です。

1. Docker Compose で PostgreSQL 19.0 を起動し、データチェックサムを有効にして `wal_level=minimal`、コンテナのメモリ上限を38 GiBに設定しました。各試行で B-tree 索引6本を持つ空のテーブルを用意し、入力ファイルのページキャッシュを測定前に外しました。
2. 同じ9,559,859行を使い、ppbl には seekable Zstandard 形式、`COPY` には平文 CSV を渡しました。圧縮済み入力を展開し、平文入力と全バイトが一致することを確認しました。
3. ppbl は割当物理コア数、読み込みワーカー数、マージワーカー数をそろえ、1・2・4・8・16で各3回測りました。`COPY` は16物理コアを割り当て、1文でロードする試行を3回測りました。計測区間は SQL の実行開始から終了までです。
4. ロード後に全行と6本の索引を検査しました。CPU の平均稼働コア数は、SQL 実行中にコンテナが消費した CPU 時間を同じ区間の経過時間で割って求めました。

| ローダー | 割当物理コア | 3回のロード時間（秒） | 中央値（秒） |
| --- | ---: | --- | ---: |
| ppbl `DIRECT` | 1 | 42.999 / 41.067 / 40.708 | 41.067 |
| ppbl `DIRECT` | 2 | 21.553 / 21.628 / 21.380 | 21.553 |
| ppbl `DIRECT` | 4 | 12.247 / 12.269 / 12.253 | 12.253 |
| ppbl `DIRECT` | 8 | 7.430 / 7.407 / 7.413 | 7.413 |
| ppbl `DIRECT` | 16 | 4.633 / 4.599 / 4.615 | 4.615 |
| `COPY` | 16 | 484.170 / 530.084 / 601.363 | 530.084 |

### 16物理コアの追加計測

コア数別の計測とは別の日に、同じ PostgreSQL 19.0、入力、列定義、メモリ上限で、各方式に16物理コアを割り当てて測りました。追加比較では、この日に測った ppbl の3回の中央値を基準に倍率を求めました。各試行でロード後の行数と全行から求めた照合値が先の測定と一致することを確認し、主キーを含む6本の B-tree 索引を `amcheck` で検査して `CHECKPOINT` を実行しました。

[`pg_fastload` v1.0.0](https://github.com/yuansong/pg_fastload/releases/tag/v1.0.0) は PostgreSQL 19.0 用にソースからビルドし、CSV のロードと再起動後の整合性を確認しました。比較では `DIRECT` と `PARALLEL=ON` を指定し、`NOT NULL` 制約により直列に切り替わることを各試行のログで確認しました。ppbl は事前圧縮済み入力、`pg_fastload` と `COPY` は同じデータの平文 CSV を使いました。

| ロード方式 | 3回のロード時間（秒） | 中央値（秒） |
| --- | --- | ---: |
| ppbl `DIRECT` | 6.930 / 6.104 / 5.350 | 6.104 |
| `pg_fastload` `DIRECT`（直列に切替） | 27.819 / 28.090 / 26.381 | 27.819 |
| `COPY FROM` 後に索引6本を構築 | 41.734 / 41.098 / 40.220 | 41.098 |

ppbl と `pg_fastload` は、索引6本を持つ空の表にロードしました。`COPY` は索引なしの空の表にロードしてから主キーと5本の索引を作ります。計測にはロードと索引構築の両方を含め、3方式とも同じ列と索引を備えた表で終了します。

| 工程 | 時間の中央値（秒） | 平均稼働コア数の中央値 |
| --- | ---: | ---: |
| `COPY FROM` | 20.687 | 0.71 |
| 主キーと索引5本の構築 | 20.411 | 1.41 |

## 現行の計測入口

計測の制御、原票の整理、集計は Nushell の入口から実行する。Docker の準備とビルドには既存のセットアップ手順を使う。各入口は実行したケース、終了状態、ログ、CPU・I/O 原票を結果ディレクトリへ保存する。

| 対象 | 従来の入口 | 現行の入口 |
|---|---|---|
| 全体ケース | `bench/run.sh` | `bench/run.nu` |
| 入力生成の計時 | `bench/prepare.sh` | `bench/prepare.nu` |
| CPU 数別ケース | `bench/scale.sh` | `bench/scale.nu` |
| プロファイル | `bench/profile.sh` | `bench/profile.nu` |
| 入力経路の比較 | `bench/input-path-run.sh` | `bench/input-path-run.nu` |
| 入力区間の準備 | `bench/input-profile.nu` | `bench/input-profile.nu` |
| seekable Zstandard | `bench/seekzstd.sh` | `bench/seekzstd.nu` |
| 並列ロード全体 | `parallel/run.sh` | `parallel/run.nu` |
| 並列 CPU 数別 | `parallel/scale.sh` | `parallel/scale.nu` |
| マージの並列度 | `parallel/merge-scale.sh` | `parallel/merge-scale.nu` |
| 元ローダの段別計測 | `parallel/pgb-stages.sh` | `parallel/pgb-stages.nu` |
| 索引ソートの比較 | `parallel/sort-compare-run.sh` | `parallel/sort-compare-run.nu` |
| 整合性の計測 | `parallel/integrity.sh` | `parallel/integrity.nu` |
| 同等性の全体実行 | `parity/run.sh` | `parity/run.nu` |
| 回帰 SQL の計時 | `parity/regression.sh` | `parity/regression.nu`（準備は `regression-setup.sh`） |
| 同等性の整合性実行 | `parity/integrity-run.sh` | `parity/integrity-run.nu` |
| 整合性の個別ケース・判定 | `parity/integrity.sh` の内部処理 | `parity/integrity-case.nu`・`parity/classify-integrity.nu`（内部入口） |

`bench/prepare.nu` は入力生成を GNU time で計測して `.meta` を保存する正式な準備入口。残る `bench/prepare.sh` は機能回帰向けの無計時準備に限る。旧計測用 `.sh` の名前は対応する過去記録を示し、現行の計測は `.nu` を使う。

## PostgreSQL 18 基準の手順

CPU数別の比較は `nu bench/scale.nu` で実行する。Docker Compose、GNU time、timeoutが必要。付属のデータ生成器と計測ケースを使い、細い表・大きな列値を別領域へ置く表（TOAST）・多数の索引を持つ表を1/2/4/8/16 CPUで各3回比較する。`PARITY_LOADER`はコンテナ内の候補CLIの絶対パスで、デフォルトは元のpg_bulkload。並列度のフラグは`PARITY_WORKERS_FLAG`で指定する。実CPU上限とローダ設定、倍率、劣化なし判定を`tmp/t2-results/bench/scale-<UTC日時>/`に保存する。詳細は[同等性検証の使い方](../parity/README.md)。

未変更の pg_bulkload `798e0f2131b798b7a2ed28cf44a38620bd0cac28` を PostgreSQL 18 の専用 Docker Compose 環境で計測する。ホストの PostgreSQL は使わない。

PG18 向けの ppbl と pg_bulkload を比較するには、両方をインストールした PG18 の計測用イメージが必要です。`docker/parallel/legacy-pg18-nu-compose.yaml` はそのイメージに固定版 Nushell、現行の `.nu` スクリプト、無計時の `bench/prepare.sh` を重ねます。事前に `docker/parallel/Dockerfile` の `bench_nu_download` ステージを `ppbl-bench-nu-runtime:0.118.0` としてビルドします。次の設定はイメージ内のスクリプトを使います。

PG19 製品 image に upstream pg_bulkload は含まれない。PG18 の両ローダ比較と整合性確認にはこの専用 Compose を使う。

```nu
$env.PPBL_PG18_IMAGE = '<ppbl と pg_bulkload を含む PG18 計測用イメージ>'
$env.PARITY_COMPOSE = 'docker/parallel/legacy-pg18-nu-compose.yaml'
$env.PARITY_SCALE_COMPOSE = ''
$env.PARITY_PROJECT = 'ppbl-pg18-scale'
nu parallel/scale.nu
$env.PARITY_PROJECT = 'ppbl-pg18-merge'
nu parallel/merge-scale.nu 16 16 0 1 2 4 8
$env.PARITY_PROJECT = 'ppbl-pg18-integrity'
$env.PARITY_RESULTS = 'tmp/t4-results/pg18-integrity'
nu parallel/integrity.nu
$env.PPBL_GATE_COMPOSE = 'docker/parallel/legacy-pg18-nu-compose.yaml'
$env.PPBL_GATE_PROJECT = 'ppbl-pg18-gate'
nu parallel/run.nu
```

`parallel/integrity.nu` は `PARITY_COMPOSE`・`PARITY_PROJECT`・`PARITY_RESULTS` を使う。`parallel/run.nu` と、その中から既定で呼ぶ `parallel/whole_load.nu` は `PPBL_GATE_COMPOSE`・`PPBL_GATE_PROJECT` を共有する。機能ゲートだけを実行する場合は `RUN_BENCH=0` を設定する。

索引ソート比較では、対応する PG18 のソースを `../ppbl-pg18` に用意します。`docker/parallel/sort-bench.Dockerfile` が計測用イメージ `ppbl-sort-compare:pg18-nu` を作ります。最初に直列、続いて8バックエンドの並列構成を測ります。

```nu
nu parallel/sort-compare-run.nu --pg18-context ../ppbl-pg18
nu parallel/sort-compare-run.nu --parallel --pg18-context ../ppbl-pg18
```

```sh
nu bench/run.nu
```

全体の期限は600秒。570秒で計測を打ち切り、残りの時間で専用コンテナを停止して結果を保存する。期限停止は成功扱いにしない。出力先は `tmp/t1-results/compact-<UTC日時>/`。`run.status` の終了コードと全体の実行秒数を確認する。旧8 GiB計測の `ppbl-t1` と、新しい `ppbl-t1-compact` は別のComposeプロジェクト・volumeを使う。

16 CPU・メモリ1 GiB、固定シード20261016。通常入力は形式ごとに約256 MiB（非圧縮、INPUT_BYTESで変更可能）。各条件を3回測り、比較対象の実行順を一部入れ替える。

| 条件 | ローダ | 回数 |
|---|---|---:|
| minimal、空表、10種類の表・入力特性 | DIRECT、COPY（索引あり） | 60 |
| minimal、空の細い表 | PARALLEL、BUFFERED、COPY＋索引構築 | 9 |
| minimal、細い表、既存入力1倍・2倍への追記 | 5方式 | 30 |
| replica、空の細い表 | 5方式 | 15 |

計114回。10種類は細い表、TOAST、多数の索引、重複OLD、重複NEW、CHECK、FILTER、部分・式・INCLUDE索引、ICU照合順序、固定長入力。全条件の直積ではない。DIRECT/PARALLEL/BUFFEREDの制御ファイルを各ケースの結果と一緒に保存する。COPY＋索引構築は索引の削除・再構築を含む。

通常計測の集計後、内訳用ビルド（`USE_PROFILE=1`）で細い表・TOAST・多数の索引を各8 MiB、DIRECTで1回ずつ計測する。内部タイマーとperf、straceの出力は `profiles/` に保存する。通常計測の集計には混ぜない。権限や環境によってプロファイラが利用できない場合は、その出力を保存して未取得と明記する。この工程も全体の600秒に含む。

入力はケースごとに `posix_fadvise(DONTNEED)` を要求し、`fincore` の結果を保存する。既存表は事前にCOPYで生成する。表や索引のキャッシュはcoldを保証しない。ホスト全体のキャッシュは変更しない。小規模入力にはプロセス起動・接続時間の影響が大きく、大規模入力のスループットの代用にはしない。

ロードの時間はコマンド起動から終了まで。ロード後のVACUUM FREEZE ANALYZEとCHECKPOINTは別計測。WAL統計、cgroupのI/O統計、物理サイズを保存する。WAL・I/O統計は専用コンテナ内でもバックグラウンド処理を含むので、個別関数の厳密な書き込み量としては扱わない。

未変更のpg_bulkloadの回帰テスト、amcheck、異常終了試験、不具合の再現・原因調査は実施しない。計測が失敗した場合は出力と条件を保存する。

## CPU上限ごとに元ローダと候補を比較する

`bench/scale.nu` は細い表・TOAST・多数索引を、1/2/4/8/16 CPUの上限で各3回、元ローダと候補の順番を交互にして測る。候補のCLIは `PARITY_LOADER` で指定する。未指定なら両者は同じCLIを指す。ビルド用Dockerfileは `BENCH_DOCKERFILE` で切り替えられる。

同じDBで実装を選び直す必要がある場合は、コンテナ内の準備コマンドを `PARITY_PREPARE_LOADER` で指定できる。各計測の前に `baseline` または `candidate` を1引数として呼び、成功した後だけローダを計測する。設定時には `PPBL_LIBRARY_PREPARED=1` をローダへ渡し、版の選択を計測中に繰り返さない。未指定時の計測手順は変えない。

元の実装との同等性と整合性は[同等性検証](../parity/README.md)で確認する。

## seek.zst 入力経路の区間計測

`bench/seekzstd.nu` は `bench/case.nu` の索引あり・DIRECT・空表のケースを実行する。非圧縮256 MiB・1 GiB・4 GiB、
固定シード20261016、1 MiB目標フレーム、6索引、EXTENT_BLOCKS=128、メモリ38 GiB、
CPU集合0–15と1/2/4/8/16 CPUのquotaを維持する。8コアを先に測り、16は参考値。
旧新各3回、pg_bulkload plain/FIFOは各サイズで各1回だけ測る。
入力のSHA-256、キャッシュ追い出し、CPU/I/O、WAL、VACUUM・CHECKPOINT、行ダイジェストも既存どおり。
入力volumeは compose project `ppbl-task008-seekzstd` 自身のもので、生成器のハッシュとサイズが同じなら作り直さない。通常ベンチ実行中は起動を拒否する。
像に `/bench`・`/parallel`・`/parity` を焼き込んであり、ホストのディレクトリを bind mount しないので、
`DOCKER_CONTEXT=<context>` を付ければ同じコマンドが別ホストの docker で動く（像はその context で先に
`docker compose -p ppbl-t4-base -f docker/bench/compose.yaml build db` と `PPBL_GATE_IMAGE=<tag> docker compose -p ppbl-t4 -f docker/parallel/compose.yaml build db` で作る）。
結果ディレクトリは毎回新規に作り、過去の結果へ追記しない。

区間計測は別の簡略ローダを作らず、同じ実ロードの入力経路だけに時計を加える。
`input-profile.nu` は旧新ソースのコピーだけを計測用に加工する。通常版のソースとseekzstdsep自体は変更しない。
旧実装を比較するには、比較したい PG18 のソースを `../ppbl-pg18-before` に用意する。

```sh
nu bench/input-profile.nu ../ppbl-pg18-before tmp/input-profile-old old
nu bench/input-profile.nu . tmp/input-profile-new new
# 既存の通常ベンチが完了してからビルド・計測する。
docker compose -f docker/bench/input-profile-compose.yaml build old new
BENCH_OLD_IMAGE=ppbl-input-profile-old:0 \
BENCH_NEW_IMAGE=ppbl-input-profile-new:0 BENCH_INPUT_PROFILE=1 \
nu bench/seekzstd.nu
```

コピー先が存在する場合は加工を拒否する。生成したDockerfileも既存のビルド・clippy・Rustテストを維持する。
ビルド時にコピーだけをrustfmtする。`BENCH_SIZES`・`BENCH_REPEATS`で検証用の実行範囲を限定できる。
通常版の計測には `BENCH_INPUT_PROFILE` と計測用イメージを指定しない。

| 区間 | 測定範囲 |
|---|---|
| initialization | 親がopenを始めてから総レコード数が利用可能になるまで。新側は共有メモリ確保・入力スレッド起動・末尾待ちも含む |
| open / frame0_count | 各公開処理の呼び出し。新側ではopen内にもframe0の処理がある |
| frame_read_decode（旧） | 圧縮フレームの読み込みから展開バッファができるまで |
| compressed_read / decode（旧） | 上の区間内の読み込みと展開 |
| reader_reuse（新） | 既存readerから担当範囲のreaderを作るAPI。API内で行われる読み込みもここに含む |
| frame_records_write（新） | イテレータから共有slotへのレコード・境界位置の書き込み |
| producer_slot_wait（新） | 読み込み側が空きslotを待つ区間 |
| producer_publish / consumer_release（新） | slotの公開・返却と通知 |
| consumer_input_wait（新） | 処理側が入力を利用できるまで待つ区間。初期の末尾件数待ちも含む |

経過時間はCLOCK_MONOTONIC、CPU時間はCLOCK_THREAD_CPUTIME_IDで測る。
時計はフレームまたはAPI呼び出し単位で取り、レコード単位では取らない。
スレッド内で蓄積し、ロードまたは入力スレッドの終了時にだけ出力する。
`input-profile-threads.csv` はPID/TID別、`input-profile-summary.csv` はケース・区間別。
CPU使用率は `cpu_seconds / summed_wall_seconds × 100` で、1スレッドが活動中の平均使用率。
`window_cpu_cores` は最初の開始から最後の終了までの窓に対するCPU消費コア数で、間の後段処理時間も窓に含む。
`summed_wall_seconds` は並行スレッドの区間時間の合計であり、ロード全体の経過時間ではない。

区間は包含関係があるため加算しない。initializationのCPUは親スレッド自身の消費であり、
並行するproducerのCPUは別行になる。旧の展開までと新のレコード書き込みまでは出口が異なるため、
両者を同一区間の速度比として扱わない。旧側のCSV境界検出はフィールド分割と一体で、この内訳には含まれない。
入力経路の変更による性能差の主比較は通常版の全体ベンチで行い、この計測は待ちとCPU消費の所在を調べる。
旧新で時計の呼び出し回数も異なるので、計測版の全体時間は通常版の結果へ混ぜない。
必要な区間・フレーム数・入力スレッド・正常終了結果が欠けたケースは集計エラーにする。

## 同じ入口・出口で比較する入力ベンチ

`bench/input-path-run.nu` は入力開始から全担当レコードのCSVフィールド位置が揃うまでを
旧新で比較する。型変換、ヒープ配置、索引構築は実行しない。
既定は展開状態256MiB、8・1・2・4ワーカー、各3回。新 source の4列生成器で作った
同じ入力 volume を旧新で読む。生成器も結果の原票へ保存する。1MiBフレーム、
キャッシュ退避、CPU上限、コンテナ設定は既存ベンチと揃える。

| 区間 | 共通の入口と出口 |
|---|---|
| catalog | 入力open開始からseek tableと通常フレームの件数取得まで。新側は同じreaderのtotal_records()もここで取得 |
| input_to_fields | catalog終了から全担当レコードのフィールド分割完了まで |
| total | 上記二つを含む連続した時間 |

後半には旧側の末尾件数取得、ワーカー起動、各ワーカーのopenと読み込みを含む。
旧側は実装の`walk`と`next_record`、
新側は実装の`Reader::walk`と`split_record_to`を通す。
フィールド配列は両方ともワーカー内で再利用する。
新側は親で件数情報を取得した後、各処理ワーカーがseekzstdsepを1回openし、担当frameを直接読む。
入力用の共有メモリ・専用入力スレッド・通知待機は使用しない。レコードイテレータから
再利用する1フレーム分のバッファへ直接コピーし、コピー後の長さを終端位置配列へ保存する。
1フレーム分が揃ってからフィールド分割・処理する。入力経路ではwrite_toを使わない。
into_bytes()による再展開は行わない。入口・出口を揃えた比較はtotalで行う。

CPU使用率は各区間のコンテナcgroup CPU時間差分を同じ経過時間で割り、100%を1コアとする。
並行スレッドの経過時間は足さない。製品既定値に合わせて旧はCPU固定なし、
新は処理ワーカーをCPUへ固定するため、この差も含む構成比較となる。
両者を同じ指定にする場合は`BENCH_AFFINITY=true`または`false`を渡す。

最初の独立した検証パスで分割後のバイト列・フィールド位置・件数の一致を確認する。
計時する3回ではハッシュ計算を行わない。2回目は旧新の実行順を反転する。
結果は`input-path-verified.csv`、`input-path-runs.csv`、`input-path-summary.csv`に保存する。
区間ごとの中央値は別々に求めるため、中央値同士の和とtotal中央値は一致するとは限らない。
小さい入力では初期化費用が大きく、後段のソート・索引構築も含まないため、
全体ロードの性能倍率とは区別する。

同じ PostgreSQL 18 環境で入力経路を比較する。旧実装と直接読み込み版のソースをそれぞれ `../ppbl-pg18-old` と `../ppbl-pg18-new` に用意し、`ppbl-t1:0` を事前にビルドする。

```nu
nu bench/input-path-prepare.nu ../ppbl-pg18-old tmp/input-path-old old
nu bench/input-path-prepare.nu ../ppbl-pg18-new tmp/input-path-new new
docker compose -f docker/bench/input-path-compose.yaml build old new
```

旧側のソースには末尾からレコード数を読む `read_record_count` が必要で、新側では処理ワーカーが seekzstdsep の reader を直接使う。準備スクリプトは各ソースのコピーに、対応する計測コードと固定版 Nushell を加える。

`input-path-part-summary.csv`には後半の4区間を記録する。BENCH_COMBINED=falseが既定で、
③読み込みと④フィールド分割をフレーム単位で個別に計測する。比較元も同じ計測器でビルドする。
保存済みの合算計測にだけBENCH_COMBINED=trueを指定する。

| 区間 | 旧実装 | seekzstdsep版 |
|---|---|---|
| preparation | 末尾フレーム件数確認 | catalogで取得済みの総件数を返す |
| worker_start | 親の作成〜READY待ちと、子の起動要求〜callback開始（1ワーカーは親のCPU設定） | 同左 |
| frame_input | 各ワーカーのopen・フレーム読み込み・展開と走査管理（CSV分割を除く） | 各ワーカーのopen・読み込み・展開・レコード境界取得・ローカルバッファへのコピー（CSV分割を除く） |
| fields_receive | レコード境界検出とCSVフィールド分割 | 取得済みレコード境界を使ったCSVフィールド分割 |

内訳は`CLOCK_MONOTONIC`と`CLOCK_THREAD_CPUTIME_ID`をフレーム/処理単位で採り、
入れ子の子区間を親から除いたスレッド別累積値。レコードごとには時計を読まない。
各scopeのCLOCK_MONOTONIC開始・終了時刻も保存する。`elapsed_seconds`は同じ区間の
最初の開始から最後の終了までの実時間、`seconds`は従来のスレッド別累積時間。
`cpu_percent_median`は各回の区間CPU時間合計/区間実時間から求める。100%を1コアとし、
他区間のCPU時間は含めない。区間同士の測定窓は重なるため、利用率を区間間で加算しない。
測定窓には子scopeや複数呼び出し間の空白も含む。その窓に対して当該区間に帰属するCPU使用量を示す。
`parts_sum`は4区間の累積値の和。入力と処理が並行し、ワーカー起動中にも入力が動くので、
この和を経過時間として扱わない。実際に4区間全体にかかった時間は従来どおり
`input-path-summary.csv`の`input_to_fields`で、同じ窓のコンテナCPU占有率もそこに保存する。
worker_startには新規PG子プロセスのfork後からcallback開始までのプロセスCPU時間も含む。
子の起動時間は共通のlaunch要求時刻から測るため、親の待ちと子同士の待ちは累積値では重なる。
報告の書き戻し・終了通知・コンテナ内の他の活動などscope外のCPUはコンテナ全体にだけ含まれる。
各区間単独の出口は旧新で異なるため、個々の区間の速度比を同一処理の改善率とは解釈しない。

保存済み共有リング方式を比較元にする場合は`BENCH_OLD_STYLE=new`を指定し、
`BENCH_OLD_IMAGE`と`BENCH_OLD_SOURCE`で保存済み比較版を選ぶ。
`BENCH_NEW_STYLE`は直接読み込み版では`old`（既定）、保存済み共有リング版では`new`を指定する。
ここでstyleは③と④が同じスレッドか、別スレッドかの検証指定であり、実装の新旧を表すものではない。
`BENCH_AFFINITY=true`で両版のCPU固定も揃える。画像名・ソースハッシュは結果に保存する。
