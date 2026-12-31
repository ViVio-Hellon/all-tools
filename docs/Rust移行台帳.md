# Rust 移行台帳

最終目標は、日報複合ツールを全部 Rust にして、ラインPC の Python・Flask の有無に左右されなくすることです。
**修正の依頼を待たずに、全部の業務機能を、この台帳の順番で1区切りずつ切り替えます**(2026-12-31 に方針を変更。前は「修正の依頼が来た機能から」)。この台帳は、いま何が Python に残っているか、どの単位で切り替えるか、何をもって「同じ」と言うかを決めるものです。
前の状態には、ブランチ `before-switch` で戻れます。

| 段 | 中身 | 状態 |
|---|---|---|
| 第1段 | 起動・待ち受け・通知・状態・停止を exe に集める(1.6.0) | 済み |
| 第2段 | この台帳 | 済み |
| 第3段 | 下の「区切り」を1つずつ Rust へ | 進めている(進みは「7. 進みぐあい」) |
| 第4段 | Python と、使わなくなった起動ファイルを外す | 最後(**利用者の返事のあと**) |

## 1. 切り替えの決まり

1. 振り分けは「Rust にある道は Rust、無ければ Python へ中継」(`src-tauri/core/src/relay.rs`)。窓とブラウザ版で同じ
2. **データの持ち主を2つにしない。** 下の「区切り」は、同じ状態(メモリ・手元DB の表・共有の表)を読み書きする道をまとめたもの。区切りの中は一度に切り替える
3. **「4. 順番」のとおりに進める。** 合格したら確認を待たずに次の区切りへ進み、落ちたら直してから進む。途中で修正の依頼が来たら、それを先にする。直しと切り替えは、コミットを分ける
4. 切り替える前に、いまの Python の答えを**見本**として固める(入力 → 応答の本文・手元DB・CSV・帳票の HTML)。Rust の答えと1バイトずつ比べる。
   違ったら、見本や試験を都合よく変えずに原因を調べる。Python の側の誤りと思うときも、いまの動きに合わせて、この台帳に記録する
5. **切り替えた機能は、設定で Python の処理に戻せるようにする。** Python の側は、利用者が「現場で使って問題が無い」と言うまで残す(版が進んだだけでは消さない)
6. app_id・保存先・DB の形・画面・帳票・印刷の位置・**日報の集計CSV の列とファイル名と置き場所**は変えない。Access・Excel・Word は cscript → VBScript のまま(Rust から同じ `.vbs` を起こす)
7. 途中のどの版でも、ラインPC に追加の部品は要らない
8. 作り終えた土台の部品は作り直さず、使う区切りで画面につなぐ
9. 共有DB と実データを、試験で書き換えない。共有DB へ書く区切りは、試験用の DB で「途中で通信が切れる」「同じ物を2回送る」「2台が同時に書く」も確かめる
10. パスワードの値・作業者名・納入先を、コード・文書・ログ・試験・見本に書かない(このリポジトリは公開)
11. 現場の版の入れ替えは、利用者が決める

### 1つの区切りの進め方

1. いまの Python の答えを見本として固める(応答の本文・手元DB・CSV・帳票の HTML)
2. Rust に移し、画面につなぐ
3. 見本との比べ・画面の操作・連携契約の試験を、Windows の Actions で通す
4. この台帳に結果を書き、版を上げて push する
5. 合格したら次の区切りへ。実機でしか確かめられないことは「8. 実機待ち」に書いて、止まらずに進む

### 止まって聞くとき

- 仕様を変えないと進めないとき・既存のデータの形を変える必要があるとき
- 残りが、現場の結果待ちのものと、Python を取り除く作業(撤1・撤2・入3 の最後の片付け)だけになったとき

## 2. いまの大きさ(1.6.0。試験を除く .py の行数。およそ)

| まとまり | 行数 | 主なもの |
|---|---|---|
| 入口・起動(直下・`portal/`) | 11,000 | 大きなタブ・大設定・タブ表示権限・案内表示・管理者以外停止 |
| 日報(`tools/nippou`) | 74,000 | 入力・検査・時間の割り振り・集計・CSV・Access・グラフ・GW計算・印刷 |
| 看板(`tools/kanban`) | 28,000 | 盤・発注と出荷・共有DB とのやり取り・統計・マスタ |
| カレンダー(`tools/calendar`) | 22,000 | 休みと連絡・取り込み元との同期・印刷・マスタ |
| 点検表(`tools/inspection`) | 13,000 | 点検表を探す・Excel と Word のプレビューと印刷 |

`remote_stop.py`・`ui_memory.py`・`save_out.py`・`launch_guard.py` は、同じ物が5か所(4か所)にあります。Rust では1つになります。
画面の JS・CSS は移しません(HTML を組み立てる側だけが Rust になる)。

## 3. 区切り(切り替える単位)

「重さ」は 小・中・大。「見本」は、同じ結果かを確かめるために今ある試験です。

### 済んでいるもの

| 番号 | 中身 | いまの場所 |
|---|---|---|
| 済1 | 窓・起動・2つ目の判断・通知・`--status`・`--stop` | `src-tauri/src/` `src-tauri/core/` |
| 済2 | ブラウザ版の待ち受け(5つ)・Host と Origin の確認・画面が居るかの見張り | `web.rs` `browser.rs` `screens.rs` |
| 済3 | CSS・JS・画像 | `statics.rs` |
| 済4 | 日報の「xlsx・手元DB の明細 → 集計 → 停止分類 → 日ごとの CSV 3本・月ごとの書き出し」の**部品**(0.2.0) | `crates/nippou-core` |
| 日1 | 日ごとの集計CSV(1.7.0・2026-12-31)。戻し方: 日報の設定・管理者の「集計CSVの作り方」 | `core/src/csv_day.rs` |
| 点1 | 点検表を探す・一覧・設定・配布設定(1.8.0・2026-12-31)。戻し方: 大設定の「処理の切り替え」 | `biz/src/inspection/` `core/src/inspection.rs` |
| 点2 | 点検表のプレビュー・印刷(1.9.0・2026-12-31)。戻し方: 点1 と同じ(まとめて戻る) | 同上 |

### 土台(どの機能より先に要る)

**土1〜土5 と土7 は、`src-tauri/biz`(`alltools-biz` 0.1.0)に作りました**(2026-12-30)。点1(1.8.0)から exe に入っています。
画面には、それぞれを使う区切りでつなぎます。くわしくは下の「土台の作り」。土6 は決めた順番(回4)で作ります。

| 番号 | 中身 | Python の元 | 見本 | 重さ |
|---|---|---|---|---|
| 土1 | 数の読み方・丸め・文字の扱い(VBA と Python の決まり) | 日報 `logic/numeric.py` `logic/calculations.py`・`docs/GW計算.md` | 日報 `test_numeric` `test_calculations`・`nippou-core` の `text.rs` | 小 |
| 土2 | 共有の読み方(第1・第2パス・3回見る・写してから読む・読めない≠無い) | 日報 `source_db.py`・カレンダー `dbkit/source_db.py`・看板 `table_refresh.py` | `test_unreadable_*` `test_file_recheck` | 中 |
| 土3 | 手元DB の開き方・壊れたときの戻し方・列の足し方 | 各ツールの `db/` `dbkit/` | `test_broken_local_db` | 中 |
| 土4 | ログ・エラーの記録(同じファイルに Python と Rust が書く期間がある) | 各ツールの `logging_*` `event_log.py` `applog.py` `trace.py` | `test_logging*` `test_log_trace` | 中 |
| 土5 | 設定・配布設定・管理者パスワードの照合(値は文書・コードに書かない)・アクセス権限 | `config.py` `distribution.py` `admin_password.py` `access_*.py` | `test_distribution*` `test_admin_*` `test_access_*` | 中 |
| 土6 | Access(`.accdb`)の読み書き。`.vbs` はそのまま、起こす側だけ | 日報 `access_bridge/` `accdb/`・看板とカレンダーの `accdb/` | `test_access_bridge` `test_reader` `test_accdb_*` | 大 |
| 土7 | 画面の覚え・フォルダーへ直接書く・フォルダー選び(5か所で同じ物) | `ui_memory.py` `save_out.py` | 入口 `test_ui_memory` `test_save_out` | 小 |

### 日報

| 番号 | 中身 | 道 | Python の元 | データの持ち主 | 重さ |
|---|---|---|---|---|---|
| 日1 | **日ごとの集計CSV**(`write_daily_set` の中だけを `nippou-core` に替える) | なし(保存・取り込み・作り直しから呼ばれる) | `reporting/csv_export.py` `logic/aggregation.py` | 出力先の CSV | 中 |
| 日2 | **月ごとの書き出し**(下の「nippou-core に足す作業」) | なし(月替わり) | `reporting/month_export.py` `services/month_rollover.py` | 出力先の CSV・書き出しを済ませた月の覚え | 中 |
| 日3 | 見るだけの画面(集計・グラフ・締め・標準作業時間・LOT で探す・コード99) | `/agg` `/graph` `/standard-time` `/records` と `/api/agg/*` `/api/graph/*` `/api/standard-time/*` | `presenters/` `services/summary.py` `logic/standard_time.py` | 読むだけ | 大 |
| 日4 | GW計算・VC計算・包装の図 | `/gw` `/vc` と `/api/gw/*` `/api/vc/*` | `logic/gw_calculation.py` `vc/` `reporting/gw_print.py` | GW の記録 | 中 |
| 日5 | **日報入力**(検査・時間の割り振り・直の決め方・保存・タブの取り合い) | `/` `/api/entry/*` `/api/shift/*` `/api/staff/*` `/api/formstop/*` `/api/tab/*` | `app/routes/entry.py` `logic/`(時間・直・検査)`services/nippou_service.py` | 手元DB の入力・メモリ | 大 |
| 日6 | 共有への送り・取り込み・控え・ほかのPC とのやり取り | `/api/settings/push` ほか | `services/push_flow.py` `local_backup.py` `csv_import.py` `handover.py` `access_bridge/pusher.py` | 共有DB・控え | 大 |
| 日7 | 日報の印刷 | `/print` `/report/nippou` | `reporting/paper.py` `print_format.py` | なし | 中 |
| 日8 | 設定・マスタ・消す・音・速報 | `/settings` `/api/settings/*` `/api/master/*` `/api/sound/*` | `presenters/settings.py` `master_admin.py` `services/flash_report.py` | 設定・共有のマスタ | 大 |

#### nippou-core に足す作業(最後に Python を外すとき残らないように)

| 足すもの | いまの Python | 決めること・気をつけること |
|---|---|---|
| **月ごとの書き出し** `month_export.write_month` | 〜_集計.csv・〜_停止集計.csv・〜_明細.csv の3本と、置き場所(`logic/month_roll.py` の `month_file_stem`・`month_folder_name`) | **手元DB の月は消していない**(2026-12-31 に実物の処理で確かめた。前の「書いたあと消す」は、この台帳の書き誤り)。書けたことを確かめてから「済んだ」と覚える順を変えない。停止集計は記号ごとの回数と時間で、日ごとの停止CSV とは形が違う |
| 正解データに「月」の見本を足す | `golden/make.py` は日ごとだけ | 月をまたぐ直・止まりが1つも無い月・ページが1枚の月を入れる |
| 手元DB から明細を作る入口 | `repo` から読む | いまの部品の入口は xlsx だけ。日1 で要る |
| 4直・5直と早出・残業 | `logic/shift.py` `services/shift_times.py` | いまの部品の直の始まりは3つまで |
| 期間の書き出し・集計の各CSV(標準作業時間・能率・LOT 検索) | `write_period_set` `write_table` ほか | 日3 と一緒でよい |

上の表の1〜3行目と、4直・5直は **0.2.0 で足しました**(2026-12-30)。早出・残業は直の始まりの決め方なので、日5 で移します。

**実物での照合は、日報が自分で行います**(日報 4.55.0〜。`services/csv_check.py`)。日ごとの3本を書くたびに、同じ手元DB の明細から
部品でも作って1バイトずつ比べ、設定・管理者の「集計CSVの照合」に、何日分を比べて違いが何件かを出します。

**日1・日2 を切り替える条件は満たしました**(2026-12-31)。「20日分以上」「1か月分以上」たまるのを待つ条件は取りやめ、
利用者から預かった現場の CSV で照合しました。写しは消し、中身はどこにも残していません。

| 比べたもの | 日数・ライン | ファイル | 違い |
|---|---|---|---|
| 現場の集計CSV 3本 と、明細を読み戻して部品で作った3本 | 54日 × 2ライン | 324 | 0 |
| いまの Python と部品(同じ明細から。日ごと) | 54日 × 2ライン | 324 | 0 |
| いまの Python と部品(共有DB の明細から。日ごと) | 4ライン・のべ190日 | 570 | 0 |
| いまの Python と部品(月ごと。現場の月の CSV は預かったものに無い) | のべ12か月分 | 48 | 0 |

わざと1つの数を変えると、12日とも気付くことも確かめました。

### 看板

| 番号 | 中身 | 道 | Python の元 | データの持ち主 | 見本 | 重さ |
|---|---|---|---|---|---|---|
| 看1 | 状態の決まり・数え方・鍵の形 | なし(部品) | `domain/state.py` `models.py` `keys.py` `closed_day.py` | なし | `test_models` `test_keys` `test_closed_day` | 小 |
| 看2 | 統計・トレース・帳票 | `/api/stats*` `/api/trace*` `/report/*` | `presenters/stats.py` `trace.py` `domain/printing.py` | 読むだけ | `test_stats` `test_trace` `test_printing` | 中 |
| 看3 | **盤**(発注・出荷・保留・コメント)と共有DB とのやり取り | `/board` `/api/board/*` `/api/comments` `/api/refresh` | `db/store.py` `db/sync.py` `db/shared.py` `presence.py` `screen.py` | 手元DB・共有DB | `test_store` `test_sync` `test_concurrency` `test_flow_multi_terminal` | 大 |
| 看4 | 設定・マスタ・表の入れ替え | `/settings` `/api/master/*` ほか | `app/routes/settings.py` `presenters/master.py` `table_refresh.py` | 設定・共有のマスタ | `test_master_*` `test_settings_*` | 大 |

### カレンダー

| 番号 | 中身 | 道 | Python の元 | データの持ち主 | 見本 | 重さ |
|---|---|---|---|---|---|---|
| 暦1 | 祝日・見せる範囲・印刷の割り付け | `/print`・部品 | `holiday.py` `view_rights.py` `printing.py` | なし | `test_holiday` `test_view_rights` `test_print_margin` | 小 |
| 暦2 | **休みと連絡**・履歴・取り込み元との同期 | `/calendar` `/history` `/api/rest` `/api/comment` `/api/sync*` ほか | `repository.py` `sync/` `sync_service.py` `importer.py` | 手元DB・取り込み元 | `test_repository` `test_sync` `test_flow_multi_terminal` | 大 |
| 暦3 | 設定・マスタ | `/settings` `/api/master*` | `master_admin.py` `presenters/settings.py` | 設定・マスタ | `test_web_master` `test_web_settings` | 中 |

### 点検表

| 番号 | 中身 | 道 | Python の元 | データの持ち主 | 見本 | 重さ |
|---|---|---|---|---|---|---|
| 点1 | 点検表を探す・一覧・設定 | `/api/inventory*` `/api/settings*` | `inspection_service.py` `settings_service.py` | 設定 | `test_inspection_service` `test_read_failure` | 小 |
| 点2 | **Excel と Word のプレビュー・印刷**(`excel_worker.vbs` はそのまま) | `/api/preview*` `/api/print*` | `excel_service.py` `print_service.py` `clipboard_image.py` `core/process_tracking.py` | メモリ(印刷の進み) | `test_excel_protocol` `test_print_service` `test_word*` | 中 |

### 入口と、最後に残るもの

| 番号 | 中身 | 道 | Python の元 | 重さ |
|---|---|---|---|---|
| 入1 | 大きなタブ・大設定・タブ表示権限・配布設定 | `/` `/api/tabs` `/api/rights/*` `/api/settings/*` `/api/distribution/*` | `portal/` | 中 |
| 入2 | 案内表示 | `/api/notice/*` | `guide_notice.py` `guide_store.py` | 中 |
| 入3 | 管理者以外停止モード(5か所で同じ物) | `/api/remote-stop*` | `remote_stop.py` | 大(4ツールが全部 Rust になってから1つにする) |
| 撤1 | **使わなくなった起動の仕組み**: 直下の `start_app.py` `process_manager.py`、`tools/<ツール>/` の `Start.vbs` `start.bat` `stop.bat` `start_app.py` `server.py` `boot_server.py` `launch_guard.py` `process_manager.py` | ― | 同左 | 小(第4段) |
| 撤2 | `bridge.py`・Flask・Python を外す | ― | 同左 | 小(全部切り替わってから) |

直下の `process_manager.py` は、**1.5.139 までのブラウザ版を止める**ためにも exe が使っています。全 PC が 1.6.0 以上になったと確かめてから消します。

### 土台の作り(`src-tauri/biz`)

見本は `scripts/rust_golden.py` が**いまの Python を動かして**作ります(`src-tauri/biz/tests/golden/`)。Python を直して見本を作り直し忘れると、
`tests/test_rust_golden.py` が落ちます。件数は、乱数の入力を足した大きい照合(`--many`。GitHub Actions で毎回流す)のもので、**違いは全部 0 件**です。

| 番号 | Rust | 比べたもの | 件数 |
|---|---|---|---|
| 土1 | `numeric.rs` `calculations.rs` `pynum.rs` `pystr.rs` | 数の読み方・四捨五入・単重と重量と合計・1画面ぶんの計算・全角半角と大文字小文字のそろえ方 | 789,653 |
| 土2 | `source_db.rs`(日報) `calendar_source_db.rs`(カレンダー) | 表の中身・行数・調べた結果・開けないときの文・書いた結果・探し方 | 5,662 |
| 土3 | `connection.rs` `sqlite_toolkit.rs` `pyjson.rs` | 読み書きの結果と断り方・無いファイルの扱い・壊れた DB の見分け・JSON の書き方 | 28,028 |
| 土4 | `text_log.rs` `event_log.rs` `log_names.rs` | 動作の記録と送り・出来事の1件/一覧/前後の動き/CSV・置き場所・片付け(ファイルは1バイトずつ) | 20,813 |
| 土5 | `user_settings.rs` `distribution.rs` `admin_password.rs` `access_rights.rs` `line_names.rs` | 端末の設定・配布設定の読み方と当て方・パスワードの照合・権限の決め方と直すところ | 70,373 |
| 土7 | `ui_memory.rs` `save_out.rs` | 画面の覚え・書き出しの名前と断り方・フォルダー選び | 10,501 |

答えの比べで分からないこと(途中で切れた写し・使用中の待ち・同時に書く・壊れた手元DB)は、Rust の試験で場面を作って確かめています。

**Coil-tools の土台とそろえた所**: 数の扱い・手元DB の道具・ログの口・JSON の書き方は、同じ作りです。
**そろえなかった所**: 四捨五入(日報は「半分は 0 から遠い方」)・ログの置き場所と名前・配布設定の形。いまの決まりが違うため、日報に合わせました。

**まだ無いもの・つなぐときに決めるもの**

| 番号 | 中身 | いつ |
|---|---|---|
| 土2 | 看板の表の読み直し(`table_refresh.py` の第1・第2パス) | 看4 |
| 土2 | 日報とカレンダーの読み方は**決まりが違う**(日報は必ず写してから。カレンダーはまず直に開く)。分けたままにした | ― |
| 土3 | 表を作る・列を足す仕事は、ツールごとに違う。土台は「開くときに呼ぶ所」だけ持つ | 各区切り |
| 土4 | Python の例外の場所と追いかけ(Rust には同じ物が無い)・裏で書くスレッド | 日8 |
| 土5 | 配布設定を**書き出す・消す** | 日8 |
| 土5 | 見本は日報だけ。看板・カレンダー・点検表・入口の設定とログは、そのツールを移すときに見本を足す(パスワードの形と画面の覚えは5か所同じ) | 各区切り |
| ― | Windows だけの断り方(`[WinError n]` の文)は、Linux の見本では比べられない。つなぐ版で、窓の試験で確かめる | 各区切り |

## 4. 順番(2026-12-30 に決定)

| 回 | 区切り | 理由 |
|---|---|---|
| 1 | 土1(作った) → **日1** | 部品(`nippou-core`)と正解データが既にある。答えが違えばすぐ分かる。日報の現場の CSV での照合は済み(324ファイル・違い0) |
| 2 | 土2・土3・土7(作った) → 点1 → 点2 | いちばん小さいツールで、共有の読み方・`.vbs` の起こし方・「全部 Rust のツール」の形を1つ作る |
| 3 | 土4・土5(作った) → 暦1 → 暦2 → 暦3 | 中くらい。手元DB と取り込み元の同期を Rust で慣らす |
| 4 | 土6 → 看1 → 看2 → 看3 → 看4 | 共有DB を複数の PC が同時に書く。暦2 の後がよい |
| 5 | 日2 → 日3 → 日4 → 日7 | 日報の、読むだけ・計算だけの所 |
| 6 | 日6 → 日5 → 日8 | 日報の本体。いちばん大きく、止まると困る |
| 7 | 入1 → 入2 → 入3 → 撤1 → 撤2 | 4ツールが全部 Rust になってから |

回ごとに版を1つ以上に分けて出します。**1つの版で2つのツールを切り替えません**(戻すときに、どちらのせいか分からなくなるため)。

## 5. 1つの区切りが「済み」になる条件

- 見本の全件で、応答・手元DB・CSV・帳票の HTML が Python と同じ(違いがあれば、理由と現場の了承をここに書く)
- その機能の単体試験と同じ場面が Rust の試験にある。通し試験(Linux・Windows の窓)が通る
- `contract_check.ps1 -Strict` と `scripts/check_windows.py` が通る
- 処理中・保存していない入力の数え方が変わっていない(`--stop` が 3 を返す場面が同じ)
- 設定で Python の処理に戻せる。戻したときの答えも同じ
- 共有DB へ書く区切りは、途中で切れる・2回送る・2台同時の試験がある
- 実機でしか分からないことを「8. 実機待ち」に書いた
- この台帳の番号を「済んでいるもの」へ移し、版と日付を書く

## 6. 気をつけること

- **手元DB を Python と Rust が同時に書く期間がある**(回3〜6)。書く表が重ならないように区切る。WAL の扱いと待ち時間(busy timeout)は両方で同じにする
- 看板は、版の違う PC が同じ共有DB を同時に使う。切り替えた版と前の版が混ざっても、書く形が同じこと(`test_flow_mixed_launch`)
- 数の丸めは、Rust の `round` ではなく、いまの Python の決まり(`nippou-core` の `text.rs`)に合わせる
- 共有のファイルは「読めない」と「無い」を分ける。1回読めなかっただけで空とみなさない
- 名前の入るデータ(作業者・除く人)を、見本・試験・記録に入れない
- 文字の見た目は同じでも、CP932 と UTF-8、全角の「−」「～」などで違うことがある。Access と CSV の区切りで見本に入れる

## 7. 進みぐあい

| 版 | 区切り | 結果 |
|---|---|---|
| 1.6.2 | (準備)ready の順 | デスクトップ版は、**窓に画面が出てから** `ready` を出す。`ready` のあとの `--status` は、すぐ 0 を返す |
| 1.7.0 | **日1** 日ごとの集計CSV | 作り物の900日(2,820ファイル。4直・5直・除く人・集計のあとで明細が変わった日を含む)と、現場の CSV 324ファイルで、違い0件 |
| 1.8.0 | **点1** 点検表を探す・一覧・設定・配布設定 | 本物の exe で同じ操作を両方にさせ、応答の本文と見出し・設定ファイル・控え・配布設定・出来事の記録が同じ。名前と「読めないフォルダの残し方」は乱数の見本でも違い0件 |
| 1.8.1 | (直し)点1 | 起動の途中で止めると点検表の Python が最長2分終わらなかった(Windows の Actions で見つかった)。外枠が閉じたら待つのをやめる |
| 1.9.0 | **点2** 点検表のプレビュー・印刷 | Excel・Word の代わりをするものを相手に、35の場面(途中で落ちる・返事が無い・Word が消える・ほかの人が開いている・中止 など)で、答え・出来事の記録・動作の記録が同じ。本物の exe で同じ操作を両方にさせて、応答と記録が同じ。Windows では、本物の `cscript` と `excel_worker.vbs` を起こす所・クリップボードの絵(画素)・プロセスの見分けも比べる |
| 1.9.1 | (直し)点2 | 開いている人の名前(ANSI)を、Rust だけ日本語に決め打ちで読んでいた(英語の Windows の Actions で見つかった)。Python と同じく、その PC の決まり → 日本語の順にした |

### 決めたことと理由

- **日1**: Rust へ渡すのは、明細ではなく**残してある集計**(画面とグラフが読むもの)。明細から計算し直すと、集計のあとで明細や
  「集計から除く」が変わった日に、画面と CSV が食い違う(いまの動きと変わる)。明細から計算し直した答えとの比べは、裏の照合が続ける。
  集計の計算そのものは、日報入力の保存と同じ持ち主なので日5 で移す
- **日1**: ファイルに置くのは日報(Python)のまま。書けなかった日を覚えて書き直す仕組みと1つにしておくため。日6 で移す
- **日1**: 作れなかったときは前の作り方で書く。集計CSV が出ないことの方が困るため
- **点1**: 持ち主は exe。Python へは写しだけを渡す(プレビューと印刷が使う)。設定ファイルと控えを書くのは exe だけ
- **点1**: 動作の記録と出来事の記録のファイルは、点検表の Python が書き続ける(1つのファイルを2つから書かない)。exe は文を渡す
- **点1**: 戻す場所は大設定に置いた。点検表の画面が動かないときにも戻せるため。どちらが受け持つかは起動のときに1度だけ決める
- **点2**: 点1 と点2 は同じ設定でまとめて戻る。一覧の持ち主と印刷の持ち主が別々になる形を作らないため
- **点2**: 終わるときは「exe が印刷を止めて Excel を閉じる → Python が記録を書き終えて終わる」の順。逆にすると最後の記録が残らない
- **点2**: 印刷の進みと、使っている Excel は、変わるたびに Python へ写しを渡す(「印刷中は止めない」の判断と画面の帯は、まだ Python にある)
- **点2**: 残った Excel の控え(`tracked_processes.json`)の形は同じ。前の処理に戻しても、前の版に戻しても、片付けられる
- **点1**: `scripts/export_distribution.py`(入口の「まとめて書き出す」)が点検表の設定ファイルへ書くのは、前と同じ。入1 で1つにする

## 8. 実機待ち

止まらずに進めるため、実機でしか確かめられないことをここに集めます。

| 番号 | 確かめること |
|---|---|
| 点1 | ストア版の Python を使う PC で、点検表の設定が前のまま見えるか(手元の領域の本当の場所を exe に渡している) |
| 点1 | 現場の共有フォルダで、検索・再読込・共有が切れたときの「前の一覧のまま」 |
| 点2 | 本物の Excel・Word で、プレビューの見た目と印刷の紙が前と同じか(Actions の PC には Excel・Word が無い) |
| 点2 | 現場のプリンター名が出るか。既定のプリンターを切り替えたあとの印刷先 |
| 点2 | この PC で同じ点検表を開いたまま印刷したときの動きと、終わったあとに Excel・Word が残らないこと |
