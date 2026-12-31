# nippou-core ── 日報の集計と CSV 出力(共通部品)

日報管理ツール(`tools/nippou`)の「xlsx を読む → 明細 → 集計 → 停止分類 → CSV」を、Rust の部品として
1つだけ作る場所です。使うのは excel-layout-csv-converter(先)と、日報管理ツール(あとで切り替え)です。

版 0.2.0。日報(4.55.0)の動きを写しました。日報 4.56.0 からは、日ごとの集計CSV をこの部品が作ります。**実物の日報での照合は、日報が裏で自分で行います**
(日報 4.55.0 の設定・管理者「集計CSVの照合」。下の「実物のブックで」は手で確かめたいとき用)。

| 版 | 足したもの |
|---|---|
| 0.2.0 | 月ごとの書き出し(`csv::write_month` ほか)・手元DB の明細から作る入口(`Detail::set`・4直・5直・作業停止④⑤・直ごとの停止の名前 `Options::stops_of`) |
| 0.1.0 | xlsx → 明細 → 集計 → 停止分類 → 日ごとの CSV 3本 |

正しい動きは、いまの日報(Python)です。CI は Windows と Linux の両方で、Python と Rust の**両方の出力**を
同じ正解データと比べ、どちらかが違えば落とします。

## 部品の使い方

```toml
[dependencies]
nippou-core = { git = "https://github.com/ViVio-Hellon/all-tools", rev = "<コミット番号>" }
```

```rust,no_run
use nippou_core::day::{Day, Options};
use nippou_core::{csv, lines, sheet, stops, xlsx};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 停止内訳。CSV に行が無い分類だけ、表の行(2つ目の引数)を使う
    let reasons = stops::parse_csv(&std::fs::read("停止内訳.csv")?);
    let picked = stops::pick(reasons.reasons, stops::Reasons::default());

    // ブックを読む。日報に使うのは1枚目のシートだけ
    let mut pages = Vec::new();
    for book in ["1.xlsx", "2.xlsx"] {
        let sheets = xlsx::read_sheets(&std::fs::read(book)?)?;
        let head = sheet::read_head(&sheets[0]);
        let line = lines::guess(&head.line_text).unwrap_or("");
        let parsed = sheet::parse(&sheets[0], line, &sheet::ShiftStarts::default());
        // parsed.problems があれば、その1冊は pages が空。parsed.notes は人に見せる知らせ
        pages.extend(parsed.pages);
    }

    // 集計して書く。同じ日・ライン・直・ページは、あとの方が勝つ
    let options = Options { stops: picked.labels(), ..Options::default() };
    for day in Day::group(pages) {
        csv::write_day(std::path::Path::new("出力先"), &day.summarize(&options))?;
    }
    Ok(())
}
```

- 置き場所・直の始まり・停止内訳・除く人は、**全部引数**です。部品が共有や設定を見に行くことはありません。
- ファイルに書かず中身だけ欲しいときは `csv::aggregate` `csv::detail` `csv::stops`(どれもバイト列)、
  置き場所だけ欲しいときは `csv::paths` を使います。
- 月ごとの書き出しは `csv::write_month(出力先, &日の並び, Month { year, month }, ライン)`。中身だけなら `csv::month_files`。
  直は**始まりの日**に付きます(月末の3直が翌月へまたいでも、始めた月のもの)。1日も無い月も見出しだけは作ります。
- 手元DB の明細から作るときは、`Page` を自分で組みます(欄は `Detail::set("lot", "…")` のように日報と同じ名前で入れる)。
- 直の始まりは `ShiftStarts([420, 900, 1370])`(0時からの分。1直・2直・3直)で渡します。
- `停止内訳.csv` が0バイトのときは、ほかの人が書いている最中かもしれないので、渡す前に断ってください。

| ファイル | 中身 |
|---|---|
| `src/xlsx.rs` | xlsx の全シートのセル(ふりがなは入れない) |
| `src/sheet.rs` | 明細。直の区画・次の直への移し・12行ごとのページ・日合計との検算 |
| `src/lines.rs` | ラインの呼び名 |
| `src/stops.rs` | 停止の分類・停止内訳 CSV・表との選び方 |
| `src/day.rs` | 直ごとの集計・ロットの行・除く人 |
| `src/csv.rs` | CSV 3本・説明2つ・置き場所。月の3本と説明 |
| `src/text.rs` | 数の読み方・丸め・足し算を Python と同じにする所 |

### 入れていないもの

- 停止内訳の**表**(伝送用ファイル.sqlite3)を読むこと。読んだ行を渡してください
- 「集計から除く」と班員名簿の表を読むこと。同じく、決まりを渡してください
- 日報の画面での入力・保存・共有への送り・グラフ・印刷・テストの直(手元DB の月は、日報も消していません)

## 正解データとは

日報の Python を**そのまま動かして**取り出した出力です。計算は書き写していません。
部品は、これと同じものを出せたら「移せた」とします。

```text
golden/cases/<見本>/
  input/      作り物のブック・停止内訳.csv・option.json(部品へ渡すもの)
  expected/   1_cells.json    xlsx を読んだ中身(全シート)
              2_pages.json    明細(直とページ)・知らせ・読めなかった理由
              3_summary.json  直ごとの集計と、ロットの行
              4_stops.json    記号 → 分類、停止の名前、停止内訳 CSV の直すところ
              month/          月ごとの書き出し(同じく、置かれる形のまま)
              csv/            実際に置かれるフォルダの形のまま(CSV と、月に1つの説明)
```

CSV は1バイトまで(BOM・CRLF・引用符も)、json は値で比べます。
集計(3)には停止の分類も入っているので、分類の関数は集計と一緒に要ります。

### option.json

| 鍵 | 中身 |
|---|---|
| `books` | 読む順。同じ日・ライン・直・ページは**あとの方が勝つ** |
| `line` | ラインを決める(無ければシートの呼び名から) |
| `shift_starts` | 直の始まり(分)。無ければ 7:00 / 15:00 / 22:50 |
| `stop_csv`・`stop_master` | 停止内訳 CSV と、表の行(`[記号, 名前]`)。分類ごとに CSV が先 |
| `months` | ブックに1日も無くても書き出す月(`[年, 月, ライン]`) |
| `exclude_worker_of`・`exclude_team_of` | 除く人・班。**名前は書かず**「どの直の作業者か」で指す(先頭の1人) |

## 試験と比べ方

`make.py` と `compare.py` は Python 3.12 だけで動きます(追加の部品は要りません)。ほかは cargo も要ります。

```text
python golden/make.py                  いまの日報の出力が、置いてある正解と同じか
python golden/make.py --update         見本と正解を作り直す
python golden/compare.py <正解> <比べる方>   2つのフォルダを比べる(--stage csv などで段を選ぶ)
python golden/random_books.py          でたらめなブックを作り、Python と Rust を直に比べる
python -m unittest discover -s tests   試験(Python と Rust の両方)
cargo test                             部品だけの試験
```

### 実物のブックで、Python 版と Rust 版を比べる

要るもの: このリポジトリ・Python 3.12・Rust(cargo。初回だけ、使う部品を取りに外へつながります)。
ブックと停止内訳は、写しを手元のフォルダに置いてください。PowerShell で、上から順に打ちます。

```text
cd crates\nippou-core

1. いまの日報(Python)で作る
python golden\make.py --books D:\比べる\ブック --out D:\比べる\日報 --stop-csv D:\比べる\停止内訳.csv --stop-master D:\比べる\伝送用ファイル.sqlite3

2. 部品(Rust)で作る。--stop-master には、1 が書いた 4_stops.json を渡す
cargo run --release --locked --example golden -- --books D:\比べる\ブック --out D:\比べる\部品 --stop-csv D:\比べる\停止内訳.csv --stop-master D:\比べる\日報\4_stops.json

3. 比べる
python golden\compare.py D:\比べる\日報 D:\比べる\部品
```

- 「一致しました」と出れば、CSV は1バイトまで、途中の値も全部同じです。
- 違うときは、ファイル・行・列の名前が出ます。その**場所だけ**を知らせてください(値は要りません)。
- `--stop-csv` と `--stop-master` は、使っていなければ省けます。1 と 2 で同じにしてください。
- ラインを決めて比べるときは、1 と 2 の両方に `--line 機側` のように付けます。
- やり直すときは、`日報` と `部品` のフォルダを消してから始めます(空でないと断ります)。
- 1 と 2 で、読めた冊数が同じことも見てください。
- ブックは**読むだけ**です。`~$` で始まるものは飛ばし、下のフォルダも見ます。
- ブックも出力も、**リポジトリの中を指すと断ります**。
- 画面には冊数と、違う場所(ファイル・行・列の名前)だけを出します。値を見るときだけ `--show` を付けます。
- `4_stops.json` を使うのは、部品が sqlite の表を読まないためです。借りるのは表の行だけで、選び方は部品が決めます。
- **出力のファイルには作業者名・納入先が入ります。** 人に渡さず、終わったら消してください。
- 作業日が `2026/8/26` のような書き方のブックは、日報が読めないので外れます(変換ツールは自分で直してから
  渡しています)。理由は出力の `2_pages.json` に出ます。

## 日報の CSV と数が合わない日(除く人がいる日)

日報には「集計から除く」(作業者・班)があり、その人が入ったページは集計・明細・停止の CSV すべてから外れます。

- 部品は、除く人を**引数で受け取ります**。部品が共有のマスタを見に行くことはありません。
- **変換ツールは除く人を渡しません**(いままでと同じ)。
- そのため、**除く人がいる日は、変換ツールの CSV と日報の CSV は数が合いません。** 不具合ではありません。

除く人の名前と理由は、コード・試験・見本・ログのどこにも書かないでください。

## 日報のまま写した、気をつけるところ

月の `_停止集計.csv` には、同じ停止が**2行ずつ**出ます(「直の合計」と「1件ずつ」の両方が入るのに、どちらかを表す
「区分」の列が無い)。Excel でそのまま足すと2倍になります。いまの日報がこの形なので、部品も同じにしてあります。

## 日報と、わざと違えているところ

**ふりがなを値に入れません。** いまの日報は、ふりがな付きのブックを取り込むと「用途」が「用途ヨウト」に
なります。正解は、ふりがなを落としてから日報に通して作っています。

次の2つは日報が例外で止まる場面で、部品は止まらないようにしています。

| 場面 | 日報 | 部品 |
|---|---|---|
| ブックの中の XML が壊れている | 例外で止まる | その1冊を「読めません」と断る |
| 時刻や数の欄に `inf`・けた違いに大きい数 | 例外で止まる | 打っていないものとして数える |

## 共有と実データに書かない

`golden/guard.py` が、決めたフォルダ(一時フォルダと出力先)の外への書き込み・外のプログラムの起動・
通信を、起きた時点で止めます。日報側が失敗を飲み込んでも、最後に落とします。

## 日報(Python)の計算を変えるとき

CI(`.github/workflows/nippou-core.yml`)は、日報の出力が正解と違うと落ちます。わざと変えたときは、
`make.py --update` で正解を作り直し、差分を目で確かめ、**同じ作業で部品も直します**。
**部品の出力に合わせて正解を直すことはしません。**

CSV の読み方・計算内容の文を変えたときは、`src/texts/` の文も同じにします(改行は LF のまま)。
