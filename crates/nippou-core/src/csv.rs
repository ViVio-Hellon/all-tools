//! CSV 3本と、年月のフォルダの説明2つ。月の書き出し([`write_month`])の3本と説明1つ
//!
//! どれも **BOM 付き UTF-8・CRLF** のバイト列です。ファイルに書くかどうかは呼ぶ側が決めます
//! ([`write_day`] は、日報と同じ置き場所へ書く近道)。

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::date::Date;
use crate::day::{DaySummary, Lot, ShiftSummary, Stop};
use crate::text::{fixed, strip, sum};

/// `集計_` の見出し。直ごとに1行
pub const AGGREGATE_FIELDS: [&str; 15] = [
    "日付",
    "ライン",
    "直",
    "合計枚数",
    "合計重量(t)",
    "作業時間合計(分)",
    "稼働時間合計(分)",
    "操業時間(分)",
    "管理ロス設備停止(分)",
    "段取り・突発停止(分)",
    "ハンドリング停止(分)",
    "その他(分)",
    "停止合計(分)",
    "稼働率(%)",
    "生産性(t/h)",
];

/// `集計明細_` の見出し。ロットの行ごとに1行
pub const DETAIL_FIELDS: [&str; 44] = [
    "日付",
    "ライン",
    "直",
    "ページ",
    "行",
    "係数処理ﾛｯﾄ数",
    "ロット№",
    "材・調質",
    "製品寸法 厚×幅×丈",
    "検入枚数",
    "梱包作業時間 開始 時",
    "梱包作業時間 開始 分",
    "梱包作業時間 終了 時",
    "梱包作業時間 終了 分",
    "作業人数",
    "合紙",
    "梱包数量 個装単位 枚数",
    "梱包数量 梱包単位 包数",
    "ＶＣ種別 両面・片面",
    "etc 反転・EX etc",
    "作業停止① 記号",
    "作業停止① 時間(分)",
    "作業停止② 記号",
    "作業停止② 時間(分)",
    "作業停止③ 記号",
    "作業停止③ 時間(分)",
    "実績合計 枚数",
    "実績合計 重量",
    "作業時間(分)",
    "単重",
    "用途コード",
    "用途名",
    "納入先",
    "包装仕様書No",
    "コイル縦割",
    "コイル横縦割",
    "作業者",
    "昼稼働",
    "作業コメント",
    "引当番号",
    "作業停止④ 記号",
    "作業停止④ 時間(分)",
    "作業停止⑤ 記号",
    "作業停止⑤ 時間(分)",
];

/// `停止内訳_` の見出し。直・記号ごとの合計と、その下に1件ずつ
pub const STOP_FIELDS: [&str; 15] = [
    "日付",
    "ライン",
    "直",
    "区分",
    "分類",
    "記号",
    "内訳",
    "ページ",
    "行",
    "LOTNO",
    "停止の位置",
    "回数",
    "停止時間(分)",
    "その直の停止に占める割合(%)",
    "休憩の時刻",
];

/// 月の `_停止集計` の見出し。行は日ごとの [`STOP_FIELDS`] と同じで、列だけを減らしたもの
pub const MONTH_STOP_FIELDS: [&str; 5] = ["記号", "内訳", "分類", "回数", "時間(分)"];

const BOM: &str = "\u{feff}";

/// Python の `csv.writer`(既定)と同じ書き方。引用符は要るときだけ
fn write<const N: usize>(
    fields: &[&str; N],
    rows: impl IntoIterator<Item = [String; N]>,
) -> Vec<u8> {
    let mut out = String::from(BOM);
    let mut line = |cells: &mut dyn Iterator<Item = &str>| {
        for (at, cell) in cells.enumerate() {
            if at > 0 {
                out.push(',');
            }
            if cell.contains([',', '"', '\r', '\n']) {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        out.push_str("\r\n");
    };
    line(&mut fields.iter().copied());
    for row in rows {
        line(&mut row.iter().map(String::as_str));
    }
    out.into_bytes()
}

/// `集計_<日付>_<ライン>.csv`
pub fn aggregate(day: &DaySummary) -> Vec<u8> {
    aggregate_of(&day.shifts)
}

fn aggregate_of<'a>(shifts: impl IntoIterator<Item = &'a ShiftSummary>) -> Vec<u8> {
    write(
        &AGGREGATE_FIELDS,
        shifts.into_iter().map(|s| {
            [
                s.report_date.clone(),
                s.line.clone(),
                s.shift.clone(),
                fixed(s.quantity, 0),
                fixed(s.weight_ton(), 2),
                fixed(s.work_minutes, 0),
                fixed(s.operating_minutes(), 0),
                fixed(s.operational_minutes(), 0),
                fixed(s.management_loss, 0),
                fixed(s.sudden_stop, 0),
                fixed(s.handling_stop, 0),
                fixed(s.other_stop, 0),
                fixed(s.stop_total(), 0),
                fixed(s.operating_rate(), 1),
                fixed(s.productivity(), 2),
            ]
        }),
    )
}

/// 数の欄を、打った形に近い字へ。**0 は空欄**(打っていないのと同じに見せる)
fn number(value: f64) -> String {
    if value == 0.0 {
        String::new()
    } else if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// 時・分。打っていなければ空欄、0 なら `00`
fn clock(value: Option<i64>) -> String {
    value.map_or(String::new(), |value| format!("{value:02}"))
}

/// `集計明細_<日付>_<ライン>.csv`
pub fn detail(day: &DaySummary) -> Vec<u8> {
    detail_of(&day.shifts)
}

fn detail_of<'a>(shifts: impl IntoIterator<Item = &'a ShiftSummary>) -> Vec<u8> {
    write(
        &DETAIL_FIELDS,
        shifts
            .into_iter()
            .flat_map(|shift| shift.lots.iter().map(move |lot| detail_row(shift, lot))),
    )
}

fn detail_row(shift: &ShiftSummary, lot: &Lot) -> [String; 44] {
    // 停止は紙の番号のまま置く。②だけ書いた行を①へ詰めない
    let stop = |no| lot.stops.iter().find(|stop| stop.no == no);
    let code = |no| stop(no).map_or(String::new(), |stop| stop.code.clone());
    let minutes = |no| stop(no).map_or(String::new(), |stop| number(stop.minutes));
    [
        shift.report_date.clone(),
        shift.line.clone(),
        shift.shift.clone(),
        lot.page.to_string(),
        lot.row_no.to_string(),
        number(lot.coefficient_lot_count),
        lot.lot_no.clone(),
        lot.material_condition.clone(),
        lot.dimension.clone(),
        number(lot.incoming_quantity),
        clock(lot.start_hour),
        clock(lot.start_minute),
        clock(lot.end_hour),
        clock(lot.end_minute),
        number(lot.worker_count),
        lot.interleaf.clone(),
        number(lot.packing_quantity),
        number(lot.packing_package_count),
        lot.vc_type.clone(),
        lot.etc.clone(),
        code(1),
        minutes(1),
        code(2),
        minutes(2),
        code(3),
        minutes(3),
        number(lot.actual_quantity),
        number(lot.actual_weight),
        number(lot.work_time),
        number(lot.unit_weight),
        lot.purpose_code.clone(),
        lot.purpose_name.clone(),
        lot.delivery_destination.clone(),
        lot.packing_spec_no.clone(),
        lot.coil_vertical_split.clone(),
        lot.coil_horizontal_split.clone(),
        shift.worker.clone(),
        shift.day_shift.clone(),
        shift.reason.clone(),
        lot.hiki_no.clone(),
        code(4),
        minutes(4),
        code(5),
        minutes(5),
    ]
}

/// 1つの記号の、直の中の合計
struct Total<'a> {
    first: &'a Stop,
    minutes: f64,
    lots: Vec<(&'a Lot, &'a Stop)>,
}

/// `停止内訳_<日付>_<ライン>.csv`。直 → 分類 → 時間の長い順
pub fn stops(day: &DaySummary) -> Vec<u8> {
    write(&STOP_FIELDS, day.shifts.iter().flat_map(stop_rows))
}

fn stop_rows(shift: &ShiftSummary) -> Vec<[String; 15]> {
    let mut found: BTreeMap<&str, Total> = BTreeMap::new();
    for (lot, stop) in shift
        .lots
        .iter()
        .flat_map(|lot| lot.stops.iter().map(move |stop| (lot, stop)))
    {
        let total = found.entry(&stop.code).or_insert_with(|| Total {
            first: stop,
            minutes: 0.0,
            lots: Vec::new(),
        });
        total.minutes += stop.minutes;
        total.lots.push((lot, stop));
    }
    // 記号の順に並んでいるので、時間が同じなら記号の順のまま残る
    let mut totals: Vec<Total> = found.into_values().collect();
    totals.sort_by(|a, b| {
        b.minutes
            .partial_cmp(&a.minutes)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let whole = sum(totals.iter().map(|total| total.minutes));
    totals.sort_by_key(|total| total.first.kind);

    let mut rows = Vec::new();
    for total in &totals {
        let row =
            |sort: &str, lot: Option<(&Lot, &Stop)>, times: usize, minutes: f64, share: String| {
                [
                    shift.report_date.clone(),
                    shift.line.clone(),
                    shift.shift.clone(),
                    sort.to_string(),
                    total.first.kind.label().to_string(),
                    total.first.code.clone(),
                    total.first.reason.clone(),
                    lot.map_or(String::new(), |(lot, _)| lot.page.to_string()),
                    lot.map_or(String::new(), |(lot, _)| lot.row_no.to_string()),
                    lot.map_or(String::new(), |(lot, _)| lot.lot_no.clone()),
                    lot.map_or(String::new(), |(_, stop)| place(stop.no)),
                    times.to_string(),
                    fixed(minutes, 0),
                    share,
                    lot.map_or(String::new(), |(_, stop)| stop.break_range.clone()),
                ]
            };
        let share = if whole > 0.0 {
            fixed(total.minutes / whole * 100.0, 1)
        } else {
            String::new()
        };
        rows.push(row(
            "直の合計",
            None,
            total.lots.len(),
            total.minutes,
            share,
        ));
        for (lot, stop) in &total.lots {
            rows.push(row(
                "1件ずつ",
                Some((lot, stop)),
                1,
                stop.minutes,
                String::new(),
            ));
        }
    }
    rows
}

/// 紙の「作業停止①」
fn place(no: u32) -> String {
    match "①②③④⑤".chars().nth((no as usize).wrapping_sub(1)) {
        Some(mark) => format!("作業停止{mark}"),
        None => format!("作業停止{no}"),
    }
}

// ------------------------------------------------------------------
// 説明と置き場所
// ------------------------------------------------------------------
/// `CSVの読み方.txt`(年月のフォルダに1つ)
pub fn legend(date: Date) -> Vec<u8> {
    let title = "集計CSVの読み方";
    let when = format!("{title}  ({}年{}月)", date.year, date.month);
    with_crlf(&include_str!("texts/legend.txt").replacen(title, &when, 1))
}

/// `計算内容.csv`(年月のフォルダに1つ)
pub fn guide() -> Vec<u8> {
    with_crlf(include_str!("texts/guide.txt"))
}

fn with_crlf(text: &str) -> Vec<u8> {
    // Windows で取り出したときに改行が変わっていても、同じものになるように
    format!("{BOM}{}", text.replace("\r\n", "\n").replace('\n', "\r\n")).into_bytes()
}

/// 日報と同じ置き場所。すべて出力先の下の道
///
/// ```text
/// <出力先>/<ライン>/集計/2026.08/CSVの読み方.txt・計算内容.csv
/// <出力先>/<ライン>/集計/2026.08/26/集計_2026-08-26_<ライン>.csv ほか2本
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub aggregate: PathBuf,
    pub detail: PathBuf,
    pub stops: PathBuf,
    pub legend: PathBuf,
    pub guide: PathBuf,
}

/// その日の5つの置き場所
pub fn paths(base: &Path, date: Date, line: &str) -> Paths {
    let line = safe_name(line);
    let month = base
        .join(&line)
        .join("集計")
        .join(format!("{:04}.{:02}", date.year, date.month));
    let day = month.join(format!("{:02}", date.day));
    let file = |kind: &str| day.join(format!("{kind}_{}_{line}.csv", date.iso()));
    Paths {
        aggregate: file("集計"),
        detail: file("集計明細"),
        stops: file("停止内訳"),
        legend: month.join("CSVの読み方.txt"),
        guide: month.join("計算内容.csv"),
    }
}

/// フォルダとファイルの名前に使えない字を除く
fn safe_name(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|ch| !r#"\/:*?"<>|"#.contains(*ch))
        .collect();
    match strip(&kept) {
        "" => "Unknown".to_string(),
        kept => kept.to_string(),
    }
}

/// その日の3本を `base` の下へ書く。説明2つは、無いか中身が違うときだけ書く
pub fn write_day(base: &Path, day: &DaySummary) -> io::Result<Paths> {
    let paths = paths(base, day.date, &day.line);
    if let Some(folder) = paths.aggregate.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(&paths.aggregate, aggregate(day))?;
    std::fs::write(&paths.detail, detail(day))?;
    std::fs::write(&paths.stops, stops(day))?;
    for (path, body) in [(&paths.legend, legend(day.date)), (&paths.guide, guide())] {
        if std::fs::read(path).ok().as_deref() != Some(&body) {
            std::fs::write(path, body)?;
        }
    }
    Ok(paths)
}

// ------------------------------------------------------------------
// 月の書き出し
// ------------------------------------------------------------------
/// 書き出す月
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub year: u32,
    /// 1〜12
    pub month: u32,
}

impl Month {
    pub fn of(date: Date) -> Month {
        Month {
            year: date.year,
            month: date.month,
        }
    }
}

/// 月の書き出しの4つの置き場所。すべて月別の出力先の下の道
///
/// ```text
/// <出力先>/<ライン>/2026.08/2026年08月_<ライン>_集計.csv・_停止集計.csv・_明細.csv
/// <出力先>/<ライン>/2026.08/CSVの読み方.txt
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthPaths {
    pub aggregate: PathBuf,
    pub stops: PathBuf,
    pub detail: PathBuf,
    pub legend: PathBuf,
}

/// その月の4つの置き場所
pub fn month_paths(base: &Path, month: Month, line: &str) -> MonthPaths {
    let line = safe_name(line);
    let folder = base
        .join(&line)
        .join(format!("{:04}.{:02}", month.year, month.month));
    let file = |kind: &str| {
        let Month { year, month } = month;
        folder.join(format!("{year:04}年{month:02}月_{line}_{kind}.csv"))
    };
    MonthPaths {
        aggregate: file("集計"),
        stops: file("停止集計"),
        detail: file("明細"),
        legend: folder.join("CSVの読み方.txt"),
    }
}

/// 月の中身4つ(どれもバイト列)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthFiles {
    pub aggregate: Vec<u8>,
    pub stops: Vec<u8>,
    pub detail: Vec<u8>,
    pub legend: Vec<u8>,
}

/// その月ぶんを作る。`days` のうち、月とラインが合う日だけを使う。**1日も無くても見出しだけは作る**
///
/// 直は始まりの日に付く(月末の3直が翌月へまたいでも、始めた月のもの)。
pub fn month_files<'a>(
    days: impl IntoIterator<Item = &'a DaySummary>,
    month: Month,
    line: &str,
) -> MonthFiles {
    let mut days: Vec<&DaySummary> = days
        .into_iter()
        .filter(|day| day.line == line && Month::of(day.date) == month)
        .collect();
    days.sort_by_key(|day| day.date);
    let shifts = || days.iter().flat_map(|day| &day.shifts);
    let stops = shifts().flat_map(stop_rows).map(|row| {
        let [_, _, _, _, kind, code, reason, _, _, _, _, times, minutes, _, _] = row;
        [code, reason, kind, times, minutes]
    });
    MonthFiles {
        aggregate: aggregate_of(shifts()),
        stops: write(&MONTH_STOP_FIELDS, stops),
        detail: detail_of(shifts()),
        legend: month_legend(month, line),
    }
}

/// 月のフォルダの `CSVの読み方.txt`
pub fn month_legend(month: Month, line: &str) -> Vec<u8> {
    let Month { year, month } = month;
    with_crlf(
        &include_str!("texts/legend_month.txt")
            .replace("{題}", &format!("{year}年{month}月 / {line}"))
            .replace("{頭}", &format!("{year:04}年{month:02}月_{line}")),
    )
}

/// その月の4つを `base` の下へ書く。説明は、無いか中身が違うときだけ書く
pub fn write_month<'a>(
    base: &Path,
    days: impl IntoIterator<Item = &'a DaySummary>,
    month: Month,
    line: &str,
) -> io::Result<MonthPaths> {
    let (paths, files) = (
        month_paths(base, month, line),
        month_files(days, month, line),
    );
    if let Some(folder) = paths.aggregate.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(&paths.aggregate, files.aggregate)?;
    std::fs::write(&paths.stops, files.stops)?;
    std::fs::write(&paths.detail, files.detail)?;
    if std::fs::read(&paths.legend).ok().as_deref() != Some(&files.legend) {
        std::fs::write(&paths.legend, files.legend)?;
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stops::Kind;

    #[test]
    fn 数の書き方() {
        for (value, want) in [
            (0.0, ""),
            (1000.0, "1000"),
            (0.505, "0.505"),
            (1.5, "1.5"),
            (-2.0, "-2"),
            (0.0000001, "0"),
            (1e20, "100000000000000000000"),
        ] {
            assert_eq!(number(value), want);
        }
        assert_eq!(
            (clock(None), clock(Some(0)), clock(Some(8))),
            ("".into(), "00".into(), "08".into())
        );
    }

    #[test]
    fn 引用符は要るときだけ() {
        let raw = write(
            &["a", "b"],
            [
                ["1,2".to_string(), "\"\n".to_string()],
                ["あ い".into(), "".into()],
            ],
        );
        assert_eq!(
            String::from_utf8(raw).unwrap(),
            "\u{feff}a,b\r\n\"1,2\",\"\"\"\n\"\r\nあ い,\r\n"
        );
    }

    #[test]
    fn 説明に全部の列がある() {
        let text = String::from_utf8(legend(Date {
            year: 2026,
            month: 8,
            day: 26,
        }))
        .unwrap();
        assert!(text.contains("集計CSVの読み方  (2026年8月)\r\n"));
        for name in AGGREGATE_FIELDS
            .iter()
            .chain(&DETAIL_FIELDS)
            .chain(&STOP_FIELDS)
        {
            assert!(text.contains(&format!("\r\n  {name}")), "{name}");
        }
        for kind in [Kind::Management, Kind::Sudden, Kind::Handling] {
            assert!(AGGREGATE_FIELDS.contains(&format!("{}(分)", kind.label()).as_str()));
        }
    }

    #[test]
    fn 置き場所() {
        let found = paths(
            Path::new("out"),
            Date {
                year: 2026,
                month: 8,
                day: 3,
            },
            " A/B:1 ",
        );
        assert_eq!(
            found.detail,
            Path::new("out/AB1/集計/2026.08/03/集計明細_2026-08-03_AB1.csv")
        );
        assert_eq!(
            paths(
                Path::new(""),
                Date {
                    year: 2026,
                    month: 8,
                    day: 3
                },
                "/"
            )
            .guide,
            Path::new("Unknown/集計/2026.08/計算内容.csv")
        );
    }
}
