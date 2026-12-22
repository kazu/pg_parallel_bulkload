# ローダの同等性とクラッシュ後の整合性を検証する

## 現行の計測入口

Docker Compose 内の同等性比較と整合性計測は `nu parity/run.nu` から実行する。回帰 SQL の計時は `parity/regression.nu`、整合性のケース実行は `nu parity/integrity-run.nu`、CPU 数別の比較は `nu bench/scale.nu` を使う。`parity/integrity-case.nu` は各ケースの計測、`parity/classify-integrity.nu` は結果判定の内部入口。実行した全条件の終了状態、ログ、CPU・I/O 原票、集計を結果ディレクトリに保存する。旧計測用 `.sh` の手順は過去記録であり、現行計測の入口には使わない。`regression-setup.sh` は回帰の準備、`crash.sh` は計測外の機能回帰として残る。

`parity/run.nu` は先に `docker/bench/compose.yaml` の `ppbl-t1:0` をビルドし、そこから parity image を作る。ベースの `ppbl-t1:0` には Nu 0.118.0 が入る。既存 tag を使い回す場合は `docker run --rm ppbl-t1:0 nu --version` で確認する。

## PostgreSQL 18.6 比較の記録

回帰テスト、整合性、強制終了と再起動、CPU数別ベンチをDocker Compose内で実行する。基準はpg_bulkload `798e0f2131b798b7a2ed28cf44a38620bd0cac28`、PostgreSQL 18.6。必要な外部コマンドはDocker（Composeを含む）、Bash、GNU time、timeout。ホストのPostgreSQLは使わない。

現行の計測入口:

```nu
nu parity/run.nu
```

開発中の停止点確認は `bash parity/crash.sh --probe`（Bash、Nushell共通）で4条件だけ実行できる。出力は`tmp/t2-results/crash-probe/`に分け、全64条件の検証には数えない。変更をまとめてから全体を実行し、無関係な工程を修正のたびに繰り返さない。

`PARITY_LOADER`で、コンテナ内にインストールされた互換CLIの絶対パスを指定する。デフォルトは元のpg_bulkload。`crash.sh`は別の容器・別の置き場でも同じマトリクスを回せるよう、compose（`PARITY_PROJECT`、`PARITY_COMPOSE`）、結果の置き場（`PARITY_RESULTS`）、容器内の準備SQL（`PARITY_PREPARE`）と一時停止するFILTER名（`PARITY_PAUSE`）、heap工程の停止点（`PARITY_HEAP_BREAK`）を環境変数で受ける（デフォルトはすべてT2の値。ppbl向けの設定は`parallel/crash.sh`）。差し替えるCLIはpg_bulkloadと同じ引数、制御ファイル、終了コードを扱うこと。`PARITY_WORKERS_FLAG`を指定すると、そのフラグ名と`PARITY_WORKERS`の値を別々の引数として渡す。`integrity-run.sh`は、`PARITY_PREPARE_LOADER`を指定すると各実行の前にコンテナ内のその準備コマンドへ`baseline`または`candidate`を1引数として渡して呼び、ローダへ`PPBL_LIBRARY_PREPARED=1`を渡す（ppbl向けの設定は`parallel/integrity.sh`）。ローダの追加ビルド・導入は各実装タスクで行う。スクリプトは引数を文字列として分割・評価しない。

- `regression.nu`: 上流のMakefileがPG18用に選択する10本の回帰SQLとexpectedを実行し、GNU time `-v` の原票を記録する。19個のSQLファイルにはバージョン別の重複がある。入力SQL、期待値、結果、差分、終了コードを保存する。`regression-setup.sh` は計測前の準備だけを担う。
- `integrity-run.sh`・`integrity.sh`: DIRECT・BUFFERED、索引事前アクセスあり・なし、INCLUDEあり・なし。基準ロードの出力を次の候補実行のreferenceへ入れ、双方向EXCEPT ALLとBADFILE・DUP BADFILEを比較する。各ロードに対して内容・NOT NULL・CHECK・uniqueとヒープ・全B-treeを独立に検査する。基準がクラッシュして出力がない場合は入力生成元の表との照合になり、基準との内容一致とは扱わない。VM・凍結と不正な可視性ビットを検査し、ロード直後のVACUUM FREEZEの実時間・WAL量・cgroup I/O差分を別に記録する。ホスト側で各条件の終了と再起動を管理し、一条件のクラッシュで後続条件を飛ばさない。
- `selftest.sh`: 一致する表を受理し、行の欠落とCHECK違反を拒否することを実DBで確認する。
- `crash.sh`: minimal・replica、小・大、索引事前アクセスあり・なし、4工程、バックエンド・サーバの64条件。デバッガで工程到達と停止状態を確認した後にSIGKILLする。pg_bulkloadの手順に従い、サーバ停止中に`pg_bulkload -r`を実行してから再起動する。ロード前またはロード後との完全一致と整合性を検査する。停止点へ到達できなかった条件は失敗。
- `bench/scale.sh`: T1の細い表・TOAST・多数の索引の16 MiB入力、minimal、空表、DIRECTを1/2/4/8/16 CPUで各3回比較する。生成器・データ・ケース本体はT1を使う。比較順序を交互にし、実際のcgroup CPU上限とローダ設定を保存する。各条件の平均時間の比と劣化なし判定をCSVへ出す。準備・ビルド・集計・停止を含めて600秒未満とし、570秒で計測を打ち切る。

結果は`tmp/t2-results/`。生の終了コードや差分を成功へ書き換えない。`allowlist.tsv`は、部分索引の特定のamcheck違反、INCLUDEのSIGSEGV、別パスの候補がINCLUDEのBUFFEREDロードを断るERROR、回帰の短時間比較のbooleanだけを記録する。部分索引違反は元の実行パスの基準観測にだけ適用し、別パスで指定した候補の破損を許容しない。INCLUDEのSIGSEGVはpg_bulkload自身の観測（基準と、pg_bulkloadで流した候補）にだけ適用する。別パスの候補（ppbl）は、pg_bulkloadの索引作りがINCLUDE索引にmergeして落ちうるWRITER=BUFFEREDのロードを、行を読む前にERRORで断る。この候補の失敗は、同じ条件の基準がSIGSEGVの行に当たり、候補のサーバが再起動せず、候補のstderrに`include_refused`行のERRORがあるときだけ`KNOWN_CANDIDATE_INCLUDE_REFUSED`とする。候補のクラッシュは失敗になる。回帰の時間比較は、該当boolean以外の全文が上流expectedのいずれかと一致する場合だけ分類する。未知の差分・停止点未到達・自己検査の失敗は失敗になる。

クラッシュの基準結果は`crash/`、別パスの候補結果は`crash-candidate/`へ保存する。予備試験はそれぞれ`-probe`を付ける。候補の実行では基準のCSV・ログを上書きせず、基準CSVがあれば条件ごとの停止点到達・検査終了値を`comparison.csv`へ比較出力する。同じ結果でも、候補自身の検査が失敗していれば成功にはしない。回帰実行器自体の非ゼロ終了は、時間比較による1件だけの差分を確認できる場合以外は失敗とする。

基準と同じCLIを比較した結果も時間の揺れで劣化なし判定がFAILになりうる。小規模ベンチで最終10倍・1コア劣化なしを達成したとは判断しない。

専用のComposeプロジェクトは`ppbl-t2`と`ppbl-t2-scale`。終了時にコンテナを停止し、ログとvolumeを残す。ホスト全体のキャッシュを操作しない。既存T0の事前アクセス・WAL・異常終了に関する観測を検証軸として引き継ぎ、minimal限定や事前アクセス禁止を導入しない。

## git_task CI

`make ci`（`git_task ci 004`）は Bash・Nushell 構文、Compose 設定、差分の空白を確認する短いチェックです。DB の回帰試験・整合性・異常終了・性能計測は実行しません。現行の全体入口は `nu parity/run.nu` です。`CI_LOG` と `CI_MAX_FILE` に git_task 規約のログと最大終了コードを保存します。
