//! 直ごとの集計を読み、まとめる(元: `services/summary.py` `logic/packing_agg.py`)
//!
//! 作って残すのは `hand.rs`。ほかのラインの控えを見るときだけ、足りない直を**ここのメモリの中で**作る

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{Days, NaiveDate};
use nippou_core::date::Date;
use nippou_core::day::{Day, Exclude, Lot, Options, ShiftSummary};
use nippou_core::stops::{Kind, Labels};
use serde_json::Value as J;

use super::store::{shift_key, Done, Kept, Key, Store};
use super::text;
use crate::log;
use crate::pynum::{strip, sum};

const NAME: &str = "nippou.services.summary";
/// ロットごとの集計は、前の日から続いている分を見つけるために、この日数だけ前から読む
const LOOK_BACK_DAYS: u64 = 2;

/// 控えで足りない集計を作るときの決まり(停止の名前・除く人)
pub struct Fill {
    stops: Labels,
    /// 停止内訳を読めなかったわけ。読めなければ、前の集計の名前を使う
    problem: String,
    exclude: Exclude,
}

impl Fill {
    pub fn read(given: &J) -> Self {
        let map = |v: &J| v.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect::<HashMap<_, _>>();
        let set = |v: &J| v.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
        Self {
            stops: map(&given["stops"]).into_iter().collect(),
            problem: text(given, "problem").into(),
            exclude: Exclude { workers: set(&given["workers"]), teams: set(&given["teams"]), roster: map(&given["roster"]) },
        }
    }
}

/// 読めない理由ではなく、Python に決めてもらうこと
pub enum Stop {
    /// 足りない集計がある。作る決まり(`fill`)をもらって、もう一度
    Lacking,
    /// ほかのラインの控えが無い
    Missing,
    Failed(String),
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

pub type Seen<T> = Result<T, Stop>;

/// 1ラインの集計を読む所
pub struct Reading {
    store: Store,
    pub line: String,
    /// ほかのラインの控えか(手元なら、足りない集計は Python が先に作ってある)
    copied: bool,
    fill: Option<Fill>,
}

pub fn first_file(places: &J) -> &Path {
    let places = || places.as_array().into_iter().flatten().filter_map(J::as_str).map(Path::new);
    places().find(|p| p.is_file()).or(places().next_back()).unwrap_or(Path::new(""))
}

pub fn day(text: &str) -> Done<Date> {
    let d: NaiveDate = text.parse().map_err(|_| format!("日付ではありません: {text}"))?;
    Ok(from_chrono(d))
}

pub fn from_chrono(d: NaiveDate) -> Date {
    use chrono::Datelike;
    Date { year: d.year() as u32, month: d.month(), day: d.day() }
}

pub fn to_chrono(d: Date) -> NaiveDate {
    NaiveDate::from_ymd_opt(d.year as i32, d.month, d.day).unwrap_or_default()
}

impl Reading {
    /// `given` の `places`(場所の候補)`copied` `fill`
    pub fn open(given: &J, line: &str) -> Done<Self> {
        let (path, copied) = (first_file(&given["places"]), given["copied"] == true);
        let store = if copied { Store::copy(path)? } else { Store::open(path)? };
        Ok(Self { store, line: line.into(), copied, fill: given.get("fill").filter(|f| f.is_object()).map(Fill::read) })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// 共有へ送っていないページの数。控えは、そのラインの分だけ
    pub fn pending(&self) -> Done<i64> {
        self.store.pending(self.copied.then_some(self.line.as_str()))
    }

    /// 期間の集計を、日付 → 直 の順に
    pub fn shifts(&self, start: Date, end: Date) -> Seen<Vec<Kept>> {
        let mut found = self.store.kept_between(start, end, &self.line)?;
        if !self.copied {
            return Ok(found);
        }
        let (have, stale): (BTreeSet<_>, _) = (found.iter().map(Kept::key).collect(), self.store.stale_shifts(&self.line)?);
        for (date, key) in self.store.saved_shifts(start, end, &self.line)? {
            if have.contains(&key) && !stale.contains(&key) {
                continue;
            }
            let fill = self.fill.as_ref().ok_or(Stop::Lacking)?;
            found.retain(|k| k.key() != key);
            if let Made::Shift(made) = rebuilt(&self.store, fill, &key)? {
                found.push(Kept { date, ..*made });
            }
        }
        found.sort_by(|a, b| (a.date, shift_key(&a.sum.shift), &a.sum.report_date).cmp(&(b.date, shift_key(&b.sum.shift), &b.sum.report_date)));
        Ok(found)
    }

    /// ロットごとの集計が見る期間の、はじめの日
    pub fn look_back(start: Date) -> Date {
        to_chrono(start).checked_sub_days(Days::new(LOOK_BACK_DAYS)).map_or(start, from_chrono)
    }
}

/// 作り直した集計
pub enum Made {
    /// テストの直(集計に入れない)
    Test,
    /// ページが無い・全部除かれた
    Empty,
    Shift(Box<Kept>),
}

/// 作業日が読めない直も同じに集計できるように、仮に置く日
const ANY_DAY: (&str, Date) = ("2000年1月1日", Date { year: 2000, month: 1, day: 1 });

/// 日報のページから、1直の集計を作る。停止の名前を読めなかったときは、残してある集計の名前を使う
pub fn rebuilt(store: &Store, fill: &Fill, key: &Key) -> Done<Made> {
    let Some(mut pages) = store.shift_pages(key)? else { return Ok(Made::Test) };
    let mut stops = fill.stops.clone();
    if !fill.problem.is_empty() {
        let (old, mut kept) = (store.kept_shift(key)?, Labels::default());
        for s in old.iter().flat_map(|(sum, _)| &sum.lots).flat_map(|l| &l.stops) {
            let code = strip(&s.code);
            if !code.is_empty() && !s.reason.is_empty() && !kept.contains_key(code) {
                kept.insert(code.into(), s.reason.clone());
            }
        }
        if !kept.is_empty() {
            log::warn(NAME, &format!("停止内訳を読めなかったので、{}/{}/{} の集計は前の名前で作ります({})", key.0, key.1, key.2, fill.problem));
        }
        kept.extend(stops);
        stops = kept;
    }
    let (text, date) = Date::parse(&key.0).map_or(ANY_DAY, |d| (key.0.as_str(), d));
    let Some(mut one) = Day::new(text, &key.1) else { return Ok(Made::Empty) };
    for mut page in pages.drain(..) {
        page.report_date = text.into();
        one.put(page);
    }
    let made = one.summarize(&Options { stops, exclude: fill.exclude.clone(), ..Options::default() });
    if made.excluded_pages > 0 {
        log::info(NAME, &format!("集計から除きました {}/{}/{} {}枚", key.0, key.1, key.2, made.excluded_pages));
    }
    Ok(made.shifts.into_iter().next().map_or(Made::Empty, |mut sum| {
        sum.report_date.clone_from(&key.0);
        Made::Shift(Box::new(Kept::new(date, sum)))
    }))
}

// ------------------------------------------------------------------
// まとめ方
// ------------------------------------------------------------------
/// 足していくための空の集計
fn blank(date: &str, line: &str, shift: &str) -> ShiftSummary {
    ShiftSummary { report_date: date.into(), line: line.into(), shift: shift.into(), ..ShiftSummary::default() }
}

fn add(to: &mut ShiftSummary, one: &ShiftSummary) {
    to.quantity += one.quantity;
    to.weight_kg += one.weight_kg;
    to.work_minutes += one.work_minutes;
    to.management_loss += one.management_loss;
    to.sudden_stop += one.sudden_stop;
    to.handling_stop += one.handling_stop;
    to.other_stop += one.other_stop;
}

/// 作業日ごとに足す
pub fn by_day(shifts: &[Kept]) -> Vec<ShiftSummary> {
    let mut out: Vec<ShiftSummary> = Vec::new();
    for s in shifts.iter().map(|k| &k.sum) {
        let at = out.iter().position(|d| d.report_date == s.report_date).unwrap_or_else(|| {
            out.push(blank(&s.report_date, &s.line, "全直"));
            out.len() - 1
        });
        add(&mut out[at], s);
    }
    out
}

/// 直の名前ごとに足す
pub fn by_shift(shifts: &[Kept]) -> Vec<ShiftSummary> {
    let mut out: Vec<ShiftSummary> = Vec::new();
    for s in shifts.iter().map(|k| &k.sum) {
        let at = out.iter().position(|d| d.shift == s.shift).unwrap_or_else(|| {
            out.push(blank("", &s.line, &s.shift));
            out.len() - 1
        });
        add(&mut out[at], s);
    }
    out.sort_by(|a, b| shift_key(&a.shift).cmp(&shift_key(&b.shift)));
    out
}

/// 1日の点(累積つき)
pub struct Point {
    pub date: Date,
    pub sum: ShiftSummary,
    pub shifts: i64,
    pub stop: f64,
    pub operating: f64,
    pub cumulative: f64,
    /// 直 → 枚数
    pub by_shift: HashMap<String, f64>,
}

impl Point {
    /// 稼働率(%)。動いた直の数で割る
    pub fn rate(&self) -> f64 {
        let whole = (1440 * self.shifts) as f64;
        if whole <= 0.0 { 0.0 } else { ((whole - self.stop) / whole * 100.0).max(0.0) }
    }
    pub fn productivity(&self) -> f64 {
        let hours = self.operating / 60.0;
        if hours > 0.0 { self.sum.weight_ton() / hours } else { 0.0 }
    }
}

pub fn points(shifts: &[Kept]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::new();
    for k in shifts {
        let s = &k.sum;
        let at = out.iter().position(|d| d.sum.report_date == s.report_date).unwrap_or_else(|| {
            out.push(Point { date: k.date, sum: blank(&s.report_date, &s.line, ""), shifts: 0, stop: 0.0, operating: 0.0, cumulative: 0.0, by_shift: HashMap::new() });
            out.len() - 1
        });
        let p = &mut out[at];
        add(&mut p.sum, s);
        *p.by_shift.entry(s.shift.clone()).or_default() += s.quantity;
        p.stop += s.stop_total();
        p.operating += s.operating_minutes();
        p.shifts += 1;
    }
    out.sort_by_key(|p| p.date);
    let mut running = 0.0;
    for p in &mut out {
        running += p.sum.quantity;
        p.cumulative = running;
    }
    out
}

/// 明細1行と、その直
#[derive(Clone, Copy)]
pub struct Row<'a> {
    pub shift: &'a Kept,
    pub lot: &'a Lot,
}

impl<'a> Row<'a> {
    fn order(&self) -> (Date, (usize, &'a str), u32, u32) {
        (self.shift.date, shift_key(&self.shift.sum.shift), self.lot.page, self.lot.row_no)
    }
    /// まとめる鍵(ロット№・用途コード・用途名・納入先・包装仕様NO)
    fn key(&self) -> [&'a str; 5] {
        let l = self.lot;
        [&l.lot_no, &l.purpose_code, &l.purpose_name, &l.delivery_destination, &l.packing_spec_no]
    }
}

/// 明細を、日付 → 直 → ページ → 行 の順に
pub fn rows(shifts: &[Kept]) -> Vec<Row<'_>> {
    let mut out: Vec<Row> = shifts.iter().flat_map(|shift| shift.sum.lots.iter().map(move |lot| Row { shift, lot })).collect();
    out.sort_by_key(Row::order);
    out
}

/// 停止の記号ごとの合計
pub struct Item<'a> {
    pub code: &'a str,
    pub reason: &'a str,
    pub kind: Kind,
    pub minutes: f64,
    pub times: i64,
}

/// 「記号 名前」
pub fn stop_text(code: &str, reason: &str) -> String {
    if reason.is_empty() { code.into() } else { strip(&format!("{code} {reason}")).into() }
}

impl Item<'_> {
    pub fn text(&self) -> String {
        stop_text(self.code, self.reason)
    }
}

/// 記号ごとに足す。長い順
pub fn rollup<'a>(rows: &[Row<'a>]) -> Vec<Item<'a>> {
    let mut out: Vec<Item> = Vec::new();
    for s in rows.iter().flat_map(|r| &r.lot.stops) {
        let at = out.iter().position(|i| i.code == s.code).unwrap_or_else(|| {
            out.push(Item { code: &s.code, reason: &s.reason, kind: s.kind, minutes: 0.0, times: 0 });
            out.len() - 1
        });
        out[at].minutes += s.minutes;
        out[at].times += 1;
    }
    out.sort_by(|a, b| b.minutes.total_cmp(&a.minutes).then_with(|| a.code.cmp(b.code)));
    out
}

/// ロット・用途・納入先ごとの合計
pub struct Group<'a> {
    pub key: [&'a str; 5],
    /// いちばんあとの行
    pub last: Row<'a>,
    /// 「作業日 直」
    pub shifts: Vec<String>,
    pub packages: f64,
    pub quantity: f64,
    pub weight_kg: f64,
    pub work: f64,
    pub stops: Vec<Item<'a>>,
}

impl Group<'_> {
    pub fn stop_minutes(&self) -> f64 {
        sum(self.stops.iter().map(|s| s.minutes))
    }
}

pub fn by_key<'a>(rows: &[Row<'a>]) -> Vec<Group<'a>> {
    let (mut places, mut groups): (HashMap<[&str; 5], usize>, Vec<Vec<Row>>) = Default::default();
    for row in rows {
        let at = *places.entry(row.key()).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[at].push(*row);
    }
    let mut out: Vec<Group> = groups.into_iter().map(|mine| {
        let mut shifts: Vec<String> = Vec::new();
        let (mut packages, mut quantity, mut weight_kg, mut work) = (0.0, 0.0, 0.0, 0.0);
        for r in &mine {
            packages += r.lot.packing_package_count;
            quantity += r.lot.actual_quantity;
            weight_kg += r.lot.actual_weight;
            work += r.lot.work_time;
            let label = format!("{} {}", r.shift.sum.report_date, r.shift.sum.shift);
            if !shifts.contains(&label) {
                shifts.push(label);
            }
        }
        Group { key: mine[0].key(), last: mine[mine.len() - 1], shifts, packages, quantity, weight_kg, work, stops: rollup(&mine) }
    }).collect();
    out.sort_by(|a, b| (b.last.shift.date, shift_key(&b.last.shift.sum.shift).0).cmp(&(a.last.shift.date, shift_key(&a.last.shift.sum.shift).0)).then_with(|| a.key[0].cmp(b.key[0])));
    out
}
