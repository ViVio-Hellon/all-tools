//! 1日ぶんの集計(直ごとの合計と、ロットの行)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::breaks;
use crate::date::Date;
use crate::sheet::{Detail, Page};
use crate::stops::{classify, is_rest, Kind, Labels};
use crate::text::{float, is_space, strip, sum};

const MINUTES_PER_DAY: f64 = 24.0 * 60.0;

/// 1日・1ラインのページ。**同じ直・ページは、あとから入れた方が勝つ**
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    date: Date,
    line: String,
    pages: BTreeMap<(String, String, u32), Page>,
}

/// 集計に渡すもの
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// 停止の記号 → 名前([`crate::stops::Picked::labels`])
    pub stops: Labels,
    /// 直ごとに名前が違うとき、直 → 名前。**ここにある直は `stops` を見ない**
    /// (日報は、保存した時点の名前を直ごとに残している)
    pub stops_of: HashMap<String, Labels>,
    /// 除く人。**空なら誰も除かない**
    pub exclude: Exclude,
}

/// 集計から除く人と班。当たる人が1人でもいるページは、集計にも CSV にも入らない
///
/// 名前を記録に残さないよう、`{:?}` では数だけを出します。
#[derive(Clone, Default)]
pub struct Exclude {
    pub workers: HashSet<String>,
    pub teams: HashSet<String>,
    /// 名前 → 班
    pub roster: HashMap<String, String>,
}

impl fmt::Debug for Exclude {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Exclude({}人・{}班)",
            self.workers.len(),
            self.teams.len()
        )
    }
}

/// 作業者の欄 → 名前の並び(連名は `・` `,` `、` `/` 空白で切る)
pub fn names_of(worker: &str) -> impl Iterator<Item = &str> {
    worker
        .split(|ch| is_space(ch) || matches!(ch, '・' | ',' | '、' | '/'))
        .filter(|name| !name.is_empty())
}

impl Exclude {
    /// 担当者の中に、集計から除く人がいるか
    pub fn hits(&self, worker: &str) -> bool {
        names_of(worker).any(|name| {
            let team = self.roster.get(name).filter(|team| !team.is_empty());
            self.workers.contains(name) || team.is_some_and(|team| self.teams.contains(team))
        })
    }
}

/// 停止1つ
#[derive(Debug, Clone, PartialEq)]
pub struct Stop {
    /// 紙の①〜⑤(1〜5)
    pub no: u32,
    pub code: String,
    /// 名前。停止内訳に無ければ空
    pub reason: String,
    pub kind: Kind,
    pub minutes: f64,
    /// 休憩の時刻。休憩の記号にだけ入る
    pub break_range: String,
}

/// 集計の明細1行。打っていない数は 0、打っていない時・分は `None`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lot {
    pub page: u32,
    pub row_no: u32,
    pub lot_no: String,
    pub material_condition: String,
    pub dimension: String,
    pub incoming_quantity: f64,
    pub start_hour: Option<i64>,
    pub start_minute: Option<i64>,
    pub end_hour: Option<i64>,
    pub end_minute: Option<i64>,
    pub worker_count: f64,
    pub interleaf: String,
    pub packing_quantity: f64,
    pub packing_package_count: f64,
    pub vc_type: String,
    pub etc: String,
    pub actual_quantity: f64,
    pub actual_weight: f64,
    pub work_time: f64,
    pub unit_weight: f64,
    pub coefficient_lot_count: f64,
    pub purpose_code: String,
    pub purpose_name: String,
    pub delivery_destination: String,
    pub packing_spec_no: String,
    pub coil_vertical_split: String,
    pub coil_horizontal_split: String,
    pub hiki_no: String,
    pub stops: Vec<Stop>,
}

/// 直1つぶんの集計
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShiftSummary {
    pub report_date: String,
    pub line: String,
    pub shift: String,
    pub pages: usize,
    /// はじめのページの作業者
    pub worker: String,
    pub day_shift: String,
    pub reason: String,
    pub quantity: f64,
    pub weight_kg: f64,
    pub work_minutes: f64,
    pub management_loss: f64,
    pub sudden_stop: f64,
    pub handling_stop: f64,
    pub other_stop: f64,
    /// 同じロットは何行あっても1つ
    pub lot_count: usize,
    pub coefficient_lot_count: f64,
    pub lots: Vec<Lot>,
}

impl ShiftSummary {
    pub fn weight_ton(&self) -> f64 {
        self.weight_kg / 1000.0
    }

    /// 停止合計(分)
    pub fn stop_total(&self) -> f64 {
        self.management_loss + self.sudden_stop + self.handling_stop + self.other_stop
    }

    /// 稼働時間(分)
    pub fn operating_minutes(&self) -> f64 {
        MINUTES_PER_DAY - self.stop_total()
    }

    /// 操業時間(分)。突発とハンドリングは引かない
    pub fn operational_minutes(&self) -> f64 {
        MINUTES_PER_DAY - self.management_loss - self.other_stop
    }

    /// 稼働率(%)
    pub fn operating_rate(&self) -> f64 {
        self.operating_minutes() / MINUTES_PER_DAY * 100.0
    }

    /// 生産性(t/h)。稼働時間が無ければ 0
    pub fn productivity(&self) -> f64 {
        let hours = self.operating_minutes() / 60.0;
        if hours <= 0.0 {
            0.0
        } else {
            self.weight_ton() / hours
        }
    }
}

/// 1日ぶんの集計。直は 1直 → 2直 → 3直 → 日勤 の順
#[derive(Debug, Clone, PartialEq)]
pub struct DaySummary {
    pub date: Date,
    pub line: String,
    pub shifts: Vec<ShiftSummary>,
    /// 除く人がいて外したページの数。**0 でなければ、除かない集計とは数が合わない**
    pub excluded_pages: usize,
}

impl Day {
    /// 作業日が読めなければ `None`
    pub fn new(report_date: &str, line: &str) -> Option<Day> {
        Some(Day {
            date: Date::parse(report_date)?,
            line: line.to_string(),
            pages: BTreeMap::new(),
        })
    }

    /// 1ページを入れる。日かラインが違えば入れずに `false`
    pub fn put(&mut self, page: Page) -> bool {
        let mine = page.line == self.line && Date::parse(&page.report_date) == Some(self.date);
        if mine {
            self.pages.insert(
                (page.report_date.clone(), page.shift.clone(), page.page),
                page,
            );
        }
        mine
    }

    /// ページを、日とラインごとに分ける。並びは日 → ライン。作業日が読めないページは入らない
    pub fn group(pages: impl IntoIterator<Item = Page>) -> Vec<Day> {
        let mut days: BTreeMap<(Date, String), Day> = BTreeMap::new();
        for page in pages {
            if let Some(date) = Date::parse(&page.report_date) {
                let day = Day {
                    date,
                    line: page.line.clone(),
                    pages: BTreeMap::new(),
                };
                days.entry((date, page.line.clone()))
                    .or_insert(day)
                    .put(page);
            }
        }
        days.into_values().collect()
    }

    /// 直ごとに集計する
    pub fn summarize(&self, options: &Options) -> DaySummary {
        let mut shifts: BTreeMap<((usize, &str), &str), Vec<&Page>> = BTreeMap::new();
        let mut excluded_pages = 0;
        for page in self.pages.values() {
            if options.exclude.hits(&page.worker) {
                excluded_pages += 1;
                continue;
            }
            shifts
                .entry((shift_order(&page.shift), &page.report_date))
                .or_default()
                .push(page);
        }
        DaySummary {
            date: self.date,
            line: self.line.clone(),
            shifts: shifts
                .values()
                .map(|pages| {
                    let labels = options.stops_of.get(&pages[0].shift);
                    summarize_shift(pages, labels.unwrap_or(&options.stops))
                })
                .collect(),
            excluded_pages,
        }
    }
}

/// 直の並び。知らない直は後ろ
fn shift_order(shift: &str) -> (usize, &str) {
    let known = ["1直", "2直", "3直", "日勤"];
    (
        known.iter().position(|name| *name == shift).unwrap_or(99),
        shift,
    )
}

fn summarize_shift(pages: &[&Page], labels: &Labels) -> ShiftSummary {
    let mut lots = Vec::new();
    for page in pages {
        if is_empty(&page.details) {
            continue;
        }
        let mut rows: Vec<&Detail> = page.details.iter().filter(|d| has_content(d)).collect();
        rows.sort_by_key(|d| d.row_no);
        lots.extend(rows.into_iter().map(|d| lot_of(page.page, d, labels)));
    }
    let first = pages[0];
    let mut out = ShiftSummary {
        report_date: first.report_date.clone(),
        line: first.line.clone(),
        shift: first.shift.clone(),
        pages: pages.len(),
        worker: first.worker.clone(),
        day_shift: first.day_shift.clone(),
        reason: first.reason.clone(),
        lot_count: lots
            .iter()
            .map(|l| &l.lot_no)
            .filter(|no| !no.is_empty())
            .collect::<BTreeSet<_>>()
            .len(),
        coefficient_lot_count: sum(lots.iter().map(|l| l.coefficient_lot_count)),
        ..ShiftSummary::default()
    };
    // 足し方(行ごとに分類で足してから、直に足す)も日報と同じ。順を変えると最後の桁が変わる
    for lot in &lots {
        let of = |kind| {
            sum(lot
                .stops
                .iter()
                .filter(|s| s.kind == kind)
                .map(|s| s.minutes))
        };
        out.quantity += lot.actual_quantity;
        out.weight_kg += lot.actual_weight;
        out.work_minutes += lot.work_time;
        out.management_loss += of(Kind::Management);
        out.sudden_stop += of(Kind::Sudden);
        out.handling_stop += of(Kind::Handling);
        out.other_stop += of(Kind::Other);
    }
    out.lots = lots;
    out
}

/// 空と見るページか。**1行目の開始(時・分)だけ**のページも空(前のページから写っただけ)
fn is_empty(details: &[Detail]) -> bool {
    details.iter().all(|d| {
        d.fields().iter().all(|(name, value)| {
            strip(value).is_empty() || (d.row_no == 1 && matches!(*name, "kz" | "kh"))
        })
    })
}

/// 集計に並べる行か。理由だけ・引当番号だけの行は並べない
fn has_content(detail: &Detail) -> bool {
    let unwatched = ["reason", "hiki_no", "box_course", "break_range"];
    detail
        .fields()
        .iter()
        .any(|(name, value)| !unwatched.contains(name) && !strip(value).is_empty())
}

fn lot_of(page: u32, d: &Detail, labels: &Labels) -> Lot {
    let text = |value: &str| strip(value).to_string();
    // nan・inf と書かれた欄も数えない(1つで合計ぜんぶが読めなくなる)
    let finite = |value: &str| float(value).filter(|n| n.is_finite());
    let number = |value: &str| finite(value).unwrap_or(0.0);
    let clock = |value: &str| finite(value).map(|n| n as i64);
    let pairs = [
        (&d.s, &d.th),
        (&d.ss, &d.ths),
        (&d.sth, &d.tht),
        (&d.s4, &d.th4),
        (&d.s5, &d.th5),
    ];
    let stops = (1..).zip(pairs).filter_map(|(no, (code, minutes))| {
        let code = text(code);
        (!code.is_empty()).then(|| Stop {
            no,
            reason: labels.get(&code).cloned().unwrap_or_default(),
            kind: classify(&code),
            minutes: number(minutes),
            break_range: if is_rest(&code) {
                breaks::normalize(&d.break_range)
            } else {
                String::new()
            },
            code,
        })
    });
    Lot {
        page,
        row_no: d.row_no,
        lot_no: text(&d.lot),
        material_condition: text(&d.zai),
        dimension: text(&d.siz),
        incoming_quantity: number(&d.ken),
        start_hour: clock(&d.kz),
        start_minute: clock(&d.kh),
        end_hour: clock(&d.sz),
        end_minute: clock(&d.sh),
        worker_count: number(&d.hit),
        interleaf: text(&d.ai),
        packing_quantity: number(&d.mai),
        packing_package_count: number(&d.tut),
        vc_type: text(&d.vc),
        etc: text(&d.et),
        actual_quantity: number(&d.con),
        actual_weight: number(&d.wei),
        work_time: number(&d.tim),
        unit_weight: number(&d.uni),
        coefficient_lot_count: number(&d.keisu),
        purpose_code: text(&d.others1),
        purpose_name: text(&d.others2),
        delivery_destination: text(&d.others3),
        packing_spec_no: text(&d.others4),
        coil_vertical_split: text(&d.others5),
        coil_horizontal_split: text(&d.others6),
        hiki_no: text(&d.hiki_no),
        stops: stops.collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(shift: &str, no: u32, lot: &str) -> Page {
        Page {
            report_date: "2026年8月26日".into(),
            line: "HVC".into(),
            shift: shift.into(),
            page: no,
            worker: format!("{shift}の人・連名の人"),
            details: vec![Detail {
                row_no: 1,
                lot: lot.into(),
                con: "2".into(),
                ..Detail::default()
            }],
            ..Page::default()
        }
    }

    #[test]
    fn 同じページは後の方が勝ち知らない直も並べる() {
        let mut day = Day::new("2026年8月26日", "HVC").unwrap();
        for one in [
            page("日勤", 1, "D"),
            page("4直", 1, "X"),
            page("2直", 1, "A"),
            page("2直", 1, "B"),
            page("1直", 1, "C"),
        ] {
            assert!(day.put(one));
        }
        assert!(!day.put(Page {
            line: "LVC".into(),
            ..page("1直", 1, "Z")
        }));
        let found = day.summarize(&Options::default());
        let got: Vec<_> = found
            .shifts
            .iter()
            .map(|s| (&*s.shift, &*s.lots[0].lot_no))
            .collect();
        assert_eq!(
            got,
            [("1直", "C"), ("2直", "B"), ("日勤", "D"), ("4直", "X")]
        );
    }

    #[test]
    fn 除く人は連名でも外れ名前は出ない() {
        let day = &Day::group([page("1直", 1, "A"), page("2直", 1, "B")])[0];
        let mut options = Options::default();
        options.exclude.workers.insert("1直の人".into());
        let found = day.summarize(&options);
        assert_eq!((found.shifts.len(), found.excluded_pages), (1, 1));
        assert!(!format!("{options:?}").contains("の人"));

        options.exclude = Exclude::default();
        options.exclude.teams.insert("1".into());
        options.exclude.roster.insert("連名の人".into(), "1".into());
        assert_eq!(day.summarize(&options).excluded_pages, 2);
        assert_eq!(day.summarize(&Options::default()).excluded_pages, 0);
    }

    #[test]
    fn 停止の名前は直ごとに替えられる() {
        let of = |shift| {
            let mut page = page(shift, 1, "A");
            assert!(page.details[0].set("s", "0") && page.details[0].set("th", "5"));
            assert!(!page.details[0].set("知らない欄", "5"));
            page
        };
        let mut options = Options::default();
        options.stops.insert("0".into(), "休憩".into());
        let labels = Labels::from_iter([("0".to_string(), "前の名前".to_string())]);
        options.stops_of.insert("2直".into(), labels);
        let found = Day::group([of("1直"), of("2直")])[0].summarize(&options);
        let names: Vec<_> = found
            .shifts
            .iter()
            .map(|s| &*s.lots[0].stops[0].reason)
            .collect();
        assert_eq!(names, ["休憩", "前の名前"]);
    }

    #[test]
    fn 開始だけのページは行にならない() {
        let mut one = page("1直", 1, "");
        one.details = vec![Detail {
            row_no: 1,
            kz: "7".into(),
            kh: "0".into(),
            ..Detail::default()
        }];
        let count = |page: Page| {
            Day::group([page])[0].summarize(&Options::default()).shifts[0]
                .lots
                .len()
        };
        assert_eq!(count(one.clone()), 0);
        one.details[0].row_no = 2;
        assert_eq!(count(one), 1);
    }
}
