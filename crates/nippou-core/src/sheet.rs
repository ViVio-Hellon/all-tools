//! 印刷フォーマットのシートを、明細(ページの並び)にする
//!
//! 1シートが1日ぶん・3直ぜんぶです。直は区画で分かれていますが、**次の直の始まり以降に始まる行は
//! 次の直のもの**なので移します(3直の 22:50〜 の行は、2直の区画の「22時台」の枠に入っている)。

use std::collections::BTreeMap;

use crate::date::Date;
use crate::text::{float, general, strip, sum};
use crate::xlsx::Sheet;

/// 直の区画。(直, はじめの行, 終わりの行, 直の合計の行)
pub const SHIFT_BANDS: [(&str, u32, u32, u32); 3] = [
    ("1直", 8, 54, 55),
    ("2直", 56, 102, 103),
    ("3直", 104, 150, 151),
];

/// 1ページに入る行の数(紙と同じ)
pub const ROWS_PER_PAGE: usize = 12;

const WORKER_COLUMN: &str = "AA";

macro_rules! detail {
    ($($name:ident $column:literal),* $(,)?) => {
        /// 明細1行。**シートに書いてある字のまま**持つ。無い欄は空
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        pub struct Detail {
            /// ページの中の何行目か(1〜12)
            pub row_no: u32,
            $(pub $name: String,)*
        }

        impl Detail {
            /// 欄の名前と中身。日報の明細(`daily_detail`)と同じ名前
            pub fn fields(&self) -> Vec<(&'static str, &str)> {
                vec![$((stringify!($name), self.$name.as_str()),)*]
            }

            /// 欄の名前で入れる([`Detail::fields`] と同じ名前)。知らない名前なら入れずに `false`
            pub fn set(&mut self, name: &str, value: &str) -> bool {
                match name {
                    $(stringify!($name) => self.$name = value.to_string(),)*
                    _ => return false,
                }
                true
            }

            fn from_row(row_no: u32, row: &Row) -> Self {
                Detail { row_no, $($name: at(row, $column).to_string(),)* }
            }
        }

        /// 中身があるとみなす列。時刻の目盛り(C)と直の合計(AA・AB)は数えない
        const CONTENT_COLUMNS: &[&str] = &[$($column,)*];
    };
}

// 欄の名前と、シートの列。列が "" の欄は、紙に無く画面だけにある(シートからは空になる)
detail! {
    lot "D", zai "E", siz "F", ken "I", kz "J", kh "K", sz "L", sh "M", hit "N", ai "O",
    mai "P", tut "Q", vc "R", et "AI",
    s "AJ", th "AK", ss "AL", ths "AM", sth "AN", tht "AO", s4 "", th4 "", s5 "", th5 "",
    con "Y", wei "Z", tim "AC", uni "AD",
    others1 "AE", others2 "AF", others3 "AG", others4 "AH", others5 "AQ", others6 "AR",
    keisu "B", reason "AP", hiki_no "", box_course "", break_range "",
}

/// 日報1ページ。同じ日・ライン・直・ページは1つだけ
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    /// 作業日。シートに書いてある字のまま(「2026年8月26日」)
    pub report_date: String,
    pub line: String,
    pub shift: String,
    pub page: u32,
    pub worker: String,
    /// 昼稼働(有 / 無)。シートには無い
    pub day_shift: String,
    /// 作業コメント。シートには無い(行ごとの理由は [`Detail::reason`])
    pub reason: String,
    pub details: Vec<Detail>,
}

/// シートの頭。入れる前に見せるもの
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Head {
    pub report_date: String,
    /// シートに書いてあるラインの呼び名。[`crate::lines::guess`] へ
    pub line_text: String,
    pub worker: String,
    pub sheet_name: String,
}

/// 読めなかった理由。`row` は直す場所(0 はブックそのもの)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub row: u32,
    pub reason: String,
}

/// 1シートを読んだ結果。**`problems` があれば `pages` は空**
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub pages: Vec<Page>,
    /// 人に見せる知らせ(移した行・合計が合わない)。読めてはいる
    pub notes: Vec<String>,
    pub problems: Vec<Problem>,
}

/// 直の始まり(0時からの分)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShiftStarts(pub [u32; 3]);

impl Default for ShiftStarts {
    /// 7:00 / 15:00 / 22:50
    fn default() -> Self {
        ShiftStarts([7 * 60, 15 * 60, 22 * 60 + 50])
    }
}

type Row<'a> = BTreeMap<&'a str, &'a str>;

fn at<'a>(row: &Row<'a>, column: &str) -> &'a str {
    row.get(column).map_or("", |text| strip(text))
}

fn number(text: &str) -> f64 {
    float(text).unwrap_or(0.0)
}

/// 作業日・ライン・作業者(E1・E2・E3)
pub fn read_head(sheet: &Sheet) -> Head {
    let cell = |reference| strip(sheet.cell(reference)).to_string();
    Head {
        report_date: cell("E1"),
        line_text: cell("E2"),
        worker: cell("E3"),
        sheet_name: sheet.name.clone(),
    }
}

/// 時・分の字 → 0時からの分。時が数でなければ `None`、分が空なら 0分
pub fn minutes(hour: &str, minute: &str) -> Option<i64> {
    let whole = |text: &str| float(text).filter(|n| n.is_finite()).map(|n| n as i64);
    let minute = match minute {
        "" => 0,
        text => whole(text)?,
    };
    whole(hour)?.checked_mul(60)?.checked_add(minute)
}

fn start_of(row: &Row) -> Option<i64> {
    minutes(at(row, "J"), at(row, "K"))
}

fn end_of(row: &Row) -> Option<i64> {
    minutes(at(row, "L"), at(row, "M"))
}

/// 区画の行のうち、**次の直のもの**の番号。`rows` は (始まり, 終わり)、`next` は次の直の1行目の (始まり, ロット)
///
/// 1. 次の直の始まり以降に始まる行
/// 2. 最後の行が次の直の始まりをまたぎ、次の直の1行目がその終わりから始まる続きの行(ロットが空)なら、
///    その最後の行。日報の1行目が続きの行になることは無いため
pub fn tail_for_next(
    rows: &[(Option<i64>, Option<i64>)],
    next: Option<(Option<i64>, &str)>,
    own: i64,
    boundary: i64,
) -> Vec<usize> {
    if boundary <= own {
        return Vec::new();
    }
    let late = |start: Option<i64>| start.is_some_and(|start| start >= boundary);
    let picked: Vec<usize> = (0..rows.len()).filter(|i| late(rows[*i].0)).collect();
    if !picked.is_empty() {
        return picked;
    }
    let crossed = || {
        let (last, next) = (rows.last()?, next?);
        let (start, mut end, first) = (last.0?, last.1?, next.0?);
        if end < start {
            end += 24 * 60;
        }
        let continues = strip(next.1).is_empty() && end.rem_euclid(24 * 60) == first;
        (continues && start < boundary && boundary < end).then(|| rows.len() - 1)
    };
    crossed().into_iter().collect()
}

struct Band<'a> {
    shift: &'static str,
    worker: &'a str,
    rows: Vec<Row<'a>>,
}

/// シート1枚を、日報のページにする。
///
/// `line` は**入れる先のライン**です(シートの呼び名ではなく、選んだもの)。
pub fn parse(sheet: &Sheet, line: &str, starts: &ShiftStarts) -> Parsed {
    let mut found = Parsed::default();
    let head = read_head(sheet);
    let refuse = |row, reason: String| Parsed {
        problems: vec![Problem { row, reason }],
        ..Parsed::default()
    };
    if Date::parse(&head.report_date).is_none() {
        let shown = if head.report_date.is_empty() {
            "(空)"
        } else {
            &head.report_date
        };
        return refuse(1, format!("作業日(E1)が読めません: {shown}"));
    }
    if strip(line).is_empty() {
        return refuse(2, "入れる先のラインが選ばれていません".into());
    }

    let rows = sheet.rows();
    let none = Row::new();
    let row = |number: u32| rows.get(&number).unwrap_or(&none);
    let mut bands: Vec<Band> = SHIFT_BANDS
        .iter()
        .map(|(shift, first, last, _)| Band {
            shift,
            worker: at(row(*first), WORKER_COLUMN),
            rows: (*first..=*last)
                .map(row)
                .filter(|row| {
                    CONTENT_COLUMNS
                        .iter()
                        .any(|column| !at(row, column).is_empty())
                })
                .cloned()
                .collect(),
        })
        .collect();

    for index in 0..bands.len() - 1 {
        let (own, boundary) = (i64::from(starts.0[index]), i64::from(starts.0[index + 1]));
        let clocks: Vec<_> = bands[index]
            .rows
            .iter()
            .map(|row| (start_of(row), end_of(row)))
            .collect();
        let next = bands[index + 1].rows.first();
        let next = next.map(|row| (start_of(row), at(row, "D")));
        let picked = tail_for_next(&clocks, next, own, boundary);
        if picked.is_empty() {
            continue;
        }
        let (here, after) = (bands[index].shift, bands[index + 1].shift);
        let (mut moved, mut kept) = (Vec::new(), Vec::new());
        for (i, row) in std::mem::take(&mut bands[index].rows)
            .into_iter()
            .enumerate()
        {
            if picked.contains(&i) {
                &mut moved
            } else {
                &mut kept
            }
            .push(row);
        }
        bands[index].rows = kept;
        let first = &moved[0];
        let when = format!("{:02}:{:02}", boundary / 60, boundary % 60);
        let how = if start_of(first).unwrap_or(0) >= boundary {
            format!("{after}の始まり({when})以降に始まる行")
        } else {
            format!("{after}の始まり({when})をまたぎ、{after}が続きの行から始まっている行")
        };
        found.notes.push(format!(
            "{how} {}行を{after}へ移しました(シートでは{here}の区画の{}時台の枠にありました)",
            moved.len(),
            at(first, "J")
        ));
        let next = &mut bands[index + 1];
        if next.worker.is_empty() {
            next.worker = moved
                .iter()
                .map(|row| at(row, WORKER_COLUMN))
                .find(|w| !w.is_empty())
                .unwrap_or("");
        }
        moved.append(&mut next.rows);
        next.rows = moved;
    }

    for band in &bands {
        for (page, chunk) in (1..).zip(band.rows.chunks(ROWS_PER_PAGE)) {
            found.pages.push(Page {
                report_date: head.report_date.clone(),
                line: line.to_string(),
                shift: band.shift.to_string(),
                page,
                worker: band.worker.to_string(),
                details: (1..)
                    .zip(chunk)
                    .map(|(row_no, row)| Detail::from_row(row_no, row))
                    .collect(),
                ..Page::default()
            });
        }
    }

    // 検算: 取り込む行の合計が、シート自身の日合計(AA3・AB3)と合うか
    let (day_count, day_weight) = (number(sheet.cell("AA3")), number(sheet.cell("AB3")));
    if day_count != 0.0 || day_weight != 0.0 {
        let total = |column| {
            sum(bands
                .iter()
                .flat_map(|b| &b.rows)
                .map(|row| number(at(row, column))))
        };
        let (count, weight) = (total("Y"), total("Z"));
        if (count - day_count).abs() > 1e-6 || (weight - day_weight).abs() > 0.05 {
            found.notes.push(format!(
                "⚠ シートの日合計と合いません: 取り込む行の合計 {}枚 {weight:.1}kg / \
                 シートの日合計(AA3・AB3) {}枚 {day_weight:.1}kg。シートと見比べてください",
                general(count),
                general(day_count)
            ));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(cells: &[(&str, &str)]) -> Sheet {
        let fixed = [("E1", "2026年8月26日"), ("E2", "HVC")];
        Sheet {
            name: "x".into(),
            cells: fixed
                .iter()
                .chain(cells)
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn 二十二時五十分の行は3直へ移る() {
        let found = parse(
            &sheet(&[
                ("D56", "A"),
                ("J56", "15"),
                ("D90", "B"),
                ("J90", "22"),
                ("K90", "50"),
                ("AA90", "移る人"),
            ]),
            "HVC",
            &ShiftStarts::default(),
        );
        let got: Vec<_> = found
            .pages
            .iter()
            .map(|p| (&*p.shift, &*p.details[0].lot, &*p.worker))
            .collect();
        assert_eq!(got, [("2直", "A", ""), ("3直", "B", "移る人")]);
        assert_eq!(found.notes.len(), 1);
    }

    #[test]
    fn 十三行目は次のページ() {
        let cells: Vec<(String, String)> = (8..=20)
            .map(|n| (format!("D{n}"), format!("L{n}")))
            .collect();
        let cells: Vec<(&str, &str)> = cells.iter().map(|(k, v)| (&**k, &**v)).collect();
        let found = parse(&sheet(&cells), "HVC", &ShiftStarts::default());
        let got: Vec<_> = found
            .pages
            .iter()
            .map(|p| (p.page, p.details.len()))
            .collect();
        assert_eq!(got, [(1, 12), (2, 1)]);
        assert_eq!(found.pages[1].details[0].row_no, 1);
    }

    #[test]
    fn 数でない時刻でも止まらない() {
        for text in ["inf", "nan", "1e300", "朝"] {
            let found = parse(
                &sheet(&[("D56", "A"), ("J56", text), ("K56", text)]),
                "HVC",
                &ShiftStarts::default(),
            );
            assert_eq!(found.pages.len(), 1, "{text}");
        }
    }
}
