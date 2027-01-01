//! 内訳番号99 の時間の表(元: `presenters/code99.py`)。集計ではなく、日報のページから数える

use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, NaiveDateTime};
use nippou_core::date::Date;
use nippou_core::day::{names_of, Day, Options};
use nippou_core::stops::Kind;
use serde_json::{json, Value as J};

use super::agg::{named, Table};
use super::store::{shift_key, Done};
use super::summary::{to_chrono, Reading};
use crate::line_names::label;
use crate::numeric::format_fixed;
use crate::pynum::Num;

const TITLE: &str = "内訳番号99 の時間";
const NO_WORKER: &str = "(作業者の欄が空)";

/// 99 を打ったページ
struct Page {
    day: Date,
    shift: String,
    worker: String,
    count: i64,
    minutes: f64,
}

#[derive(Default)]
pub struct Line {
    line: String,
    pages: Vec<Page>,
    /// 保存のある直
    saved: BTreeSet<(Date, String)>,
}

impl Line {
    fn first(&self) -> Option<Date> {
        self.pages.iter().map(|p| p.day).min()
    }
}

/// そのラインの、`end` までの 99
pub fn read(one: &Reading, end: Date) -> Done<Line> {
    let mut out = Line { line: one.line.clone(), ..Line::default() };
    for (day, page) in one.store().pages_until(end, &one.line)? {
        let (shift, worker) = (page.shift.clone(), page.worker.clone());
        out.saved.insert((day, shift.clone()));
        let Some(mut alone) = Day::new(&page.report_date, &page.line) else { continue };
        alone.put(page);
        let made = alone.summarize(&Options::default());
        let (mut count, mut minutes) = (0, 0.0);
        for s in made.shifts.iter().flat_map(|s| &s.lots).flat_map(|l| &l.stops).filter(|s| s.kind == Kind::Other) {
            count += 1;
            minutes += s.minutes;
        }
        if count > 0 {
            out.pages.push(Page { day, shift, worker, count, minutes });
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Sum {
    count: i64,
    minutes: f64,
    shifts: BTreeSet<(Date, String)>,
}

impl Sum {
    fn add(&mut self, p: &Page) {
        self.count += p.count;
        self.minutes += p.minutes;
        self.shifts.insert((p.day, p.shift.clone()));
    }
}

/// 表に出す期間と、選んだライン
struct Scene<'a> {
    picked: Option<&'a Line>,
    start: Date,
    end: Date,
    note: String,
}

impl<'a> Scene<'a> {
    fn has(&self, d: Date) -> bool {
        (self.start..=self.end).contains(&d)
    }
    fn pages(&self) -> impl Iterator<Item = &'a Page> + '_ {
        self.picked.into_iter().flat_map(|l| &l.pages).filter(|p| self.has(p.day))
    }
    fn saved(&self) -> impl Iterator<Item = &'a (Date, String)> + '_ {
        self.picked.into_iter().flat_map(|l| &l.saved).filter(|(d, _)| self.has(*d))
    }
    fn table(&self, key: &'static str, title: &'static str, columns: &[&'static str], text: &[usize], rows: Vec<Vec<String>>, empty: &'static str) -> Table {
        Table { key, title: title.into(), note: self.note.clone(), columns: named(columns), numeric: (0..columns.len()).map(|i| !text.contains(&i)).collect(), rows, empty: empty.into(), row_marks: vec![] }
    }
}

fn per_shift(minutes: f64, saved: usize) -> Num<String> {
    if saved == 0 { Ok(String::new()) } else { format_fixed(minutes / saved as f64, 1) }
}

fn days_since(first: Date, today: NaiveDate) -> i64 {
    (today - to_chrono(first)).num_days()
}

fn line_table(all: &[Line], scene: &Scene, today: NaiveDate) -> Num<Table> {
    let mut rows = Vec::new();
    for d in all {
        let mut total = Sum::default();
        d.pages.iter().filter(|p| scene.has(p.day)).for_each(|p| total.add(p));
        let saved = d.saved.iter().filter(|(day, _)| scene.has(*day)).count();
        let first = d.first();
        rows.push(vec![label(&d.line, ""), total.count.to_string(), format_fixed(total.minutes, 0)?, total.shifts.len().to_string(), saved.to_string(), per_shift(total.minutes, saved)?,
                       first.map_or(String::new(), |f| f.iso()), first.map_or(String::new(), |f| days_since(f, today).to_string())]);
    }
    Ok(scene.table("code99_lines", "ライン別", &["ライン", "回数", "合計(分)", "打った直", "保存のある直", "1直あたり(分)", "最初に打った日", "その日から(日)"], &[0, 6], rows, "読めるラインがありません"))
}

fn shift_table(scene: &Scene) -> Num<Table> {
    let mut found: BTreeMap<(usize, &str), (Sum, usize)> = BTreeMap::new();
    for (_, shift) in scene.saved() {
        found.entry(shift_key(shift)).or_default().1 += 1;
    }
    for p in scene.pages() {
        found.entry(shift_key(&p.shift)).or_default().0.add(p);
    }
    let rows = found.iter().map(|((_, shift), (s, saved))| {
        Ok(vec![shift.to_string(), s.count.to_string(), format_fixed(s.minutes, 0)?, s.shifts.len().to_string(), saved.to_string(), per_shift(s.minutes, *saved)?])
    }).collect::<Num<_>>()?;
    Ok(scene.table("code99_shifts", "直別", &["直", "回数", "合計(分)", "打った直", "保存のある直", "1直あたり(分)"], &[0], rows, "この期間に保存された直はありません"))
}

fn worker_table(scene: &Scene) -> Num<Table> {
    let mut found: BTreeMap<&str, Sum> = BTreeMap::new();
    for p in scene.pages() {
        let mut names: Vec<&str> = names_of(&p.worker).collect();
        if names.is_empty() {
            names.push(NO_WORKER);
        }
        for name in names {
            found.entry(name).or_default().add(p);
        }
    }
    let mut found: Vec<(&str, Sum)> = found.into_iter().collect();
    found.sort_by(|a, b| b.1.minutes.total_cmp(&a.1.minutes));
    let rows = found.iter().map(|(name, s)| Ok(vec![name.to_string(), s.count.to_string(), format_fixed(s.minutes, 0)?, s.shifts.len().to_string()])).collect::<Num<_>>()?;
    Ok(scene.table("code99_workers", "作業者別", &["作業者", "回数", "合計(分)", "打った直"], &[0], rows, "この期間に内訳番号99 はありません"))
}

fn month_table(scene: &Scene) -> Num<Table> {
    let (mut rows, mut before): (Vec<Vec<String>>, Option<f64>) = (Vec::new(), None);
    let (mut y, mut m) = (scene.start.year, scene.start.month);
    while (y, m) <= (scene.end.year, scene.end.month) {
        let mine = |d: Date| (d.year, d.month) == (y, m);
        let mut s = Sum::default();
        scene.pages().filter(|p| mine(p.day)).for_each(|p| s.add(p));
        let saved = scene.saved().filter(|(d, _)| mine(*d)).count();
        let mut diff = before.map_or(Ok(String::new()), |b| format_fixed(s.minutes - b, 0))?;
        if !diff.is_empty() && !diff.starts_with('-') && diff != "0" {
            diff.insert(0, '+');
        }
        rows.push(vec![format!("{y}-{m:02}"), s.count.to_string(), format_fixed(s.minutes, 0)?, s.shifts.len().to_string(), saved.to_string(), per_shift(s.minutes, saved)?, diff]);
        before = Some(s.minutes);
        (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    }
    Ok(scene.table("code99_months", "月ごとの移り変わり", &["月", "回数", "合計(分)", "打った直", "保存のある直", "1直あたり(分)", "前の月との差(分)"], &[0], rows, "期間がありません"))
}

pub fn view(all: &[Line], line: &str, start: Option<Date>, end: Date, today: NaiveDate, unread: &J, now: NaiveDateTime) -> Done<J> {
    let picked = all.iter().find(|d| d.line == line);
    let first = picked.and_then(Line::first);
    let start = start.unwrap_or_else(|| Date { day: 1, ..first.filter(|f| *f <= end).unwrap_or(end) });
    let period = format!("{} 〜 {}", start.iso(), end.iso());
    let name = label(line, "");
    let scene = Scene { picked, start, end, note: format!("{period} / {name}") };
    let every = Scene { picked: None, note: period, ..scene };
    let tables = || Ok([line_table(all, &every, today)?, shift_table(&scene)?, worker_table(&scene)?, month_table(&scene)?]);
    let tables: [Table; 4] = tables().map_err(|e: crate::pynum::NumError| e.0.to_string())?;
    let since = first.map(|f| days_since(f, today));
    let first_text = match (first, since) {
        (Some(f), Some(n)) => format!("{name} で最初に内訳番号99 が打たれた日: {}(今日まで {n}日)", f.iso()),
        _ => format!("{name} ではまだ内訳番号99 が打たれていません"),
    };
    Ok(json!({"title": TITLE, "line": line, "start": start.iso(), "end": end.iso(), "tables": tables.iter().map(Table::json).collect::<Vec<_>>(), "first_date": first.map_or(String::new(), |f| f.iso()),
              "days_since": since, "first_text": first_text, "unread": unread, "generated_at": now.format("%H:%M").to_string()}))
}
