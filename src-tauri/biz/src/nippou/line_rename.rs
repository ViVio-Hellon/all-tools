//! 前のライン名の共有の表を、正規の名前の表へ写す(コンバート)。元: `logic/line_rename.py` `services/line_rename.py`

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use rusqlite::{params_from_iter, Connection, Params, Row};
use serde_json::{json, Map, Value as J};

use super::desk::Desk;
use super::push::{add_columns, create, names, Paged, Write, BUSY, DETAIL, HEADER, PAGE, PAGES};
use super::shared_reports::is_sqlite;
use super::store::{columns, raw, why, Done};
use crate::connection::open_rw;
use crate::line_names::{same, LineName, DEFINITIONS};
use crate::log;
use crate::pyjson::py_repr;
use crate::pynum::{digit, py_float, py_int, strip, Value};
use crate::pyos::{self, file_name};
use crate::pystr::nfkc;
use crate::source_db::quote_identifier as quote;

const NAME: &str = "nippou.services.line_rename";
const TRACK: &str = "T_ライン名変換";
const TRACK_COLUMNS: [&str; 7] = ["ライン", "報告日", "直", "ページ", "旧ライン", "保存日時", "写した日時"];
pub(super) const HEADS: &str = "T_日報ヘッダー_";
pub(super) const DETAILS: &str = "T_日報明細_";

const COPY: &str = "写す";
const RECOPY: &str = "写し直す";
const SAME: &str = "写し済み";
const KEEP: &str = "このツールの分";
const DELETED_HERE: &str = "このツールで消した";
const GONE: &str = "VBA で消した";
const KINDS: [&str; 6] = [COPY, RECOPY, SAME, KEEP, DELETED_HERE, GONE];

/// ページ・行の番号。数なら整数、でなければ元の値
#[derive(Clone, Debug)]
pub(super) enum Num {
    Int(i64),
    Other(Value),
}

impl Num {
    /// `number_of`
    pub fn of(value: &Value) -> Self {
        let from = |v: f64, plain: Value| if v.is_finite() && v.fract() == 0.0 { Self::Int(v as i64) } else { Self::Other(plain) };
        match value {
            Value::Null => Self::Other(Value::Text(String::new())),
            Value::Bool(b) => Self::Int(i64::from(*b)),
            Value::Int(n) => Self::Int(*n),
            Value::Float(v) => from(*v, value.clone()),
            other => {
                let folded = nfkc(&other.py_str());
                let text = strip(&folded);
                let bare = text.trim_start_matches('-');
                if !bare.is_empty() && bare.chars().all(|c| digit(c).is_some()) {
                    if let Some(n) = py_int(text) {
                        return Self::Int(n);
                    }
                }
                py_float(text).map_or_else(|| Self::Other(Value::Text(text.into())), |v| from(v, Value::Text(text.into())))
            }
        }
    }
    pub fn value(&self) -> Value {
        match self {
            Self::Int(n) => Value::Int(*n),
            Self::Other(v) => v.clone(),
        }
    }
    fn rank(&self) -> (bool, i64, String) {
        match self {
            Self::Int(n) => (false, *n, String::new()),
            Self::Other(v) => (true, 0, v.py_str()),
        }
    }
}

impl PartialEq for Num {
    fn eq(&self, other: &Self) -> bool {
        self.rank() == other.rank()
    }
}
impl Eq for Num {}
impl PartialOrd for Num {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Num {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank().cmp(&other.rank())
    }
}

/// 日付・直・ページ
pub(super) type Place = (String, String, Num);
/// 1行(列の名前 → 値)
type Cells = BTreeMap<String, Value>;
pub(super) type Counts = BTreeMap<Place, (bool, i64)>;

pub(super) fn text_of(value: &Value) -> String {
    if *value == Value::Null { String::new() } else { value.py_str() }
}

pub(super) fn describe(key: &Place, line: &str) -> String {
    [&key.0, line, &key.1, &format!("{}ページ", key.2.value().py_str())].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 写した数が合うか
pub(super) struct Check {
    pages: [i64; 2],
    rows: [i64; 2],
}

impl Check {
    pub fn of(expected: &Counts, found: &Counts) -> Self {
        let got: Vec<(bool, i64)> = expected.keys().map(|k| found.get(k).copied().unwrap_or_default()).collect();
        let sum = |all: &mut dyn Iterator<Item = (bool, i64)>| all.fold((0, 0), |s, x| (s.0 + i64::from(x.0), s.1 + x.1));
        let (want, have) = (sum(&mut expected.values().copied()), sum(&mut got.into_iter()));
        Self { pages: [have.0, want.0], rows: [have.1, want.1] }
    }
    pub fn ok(&self) -> bool {
        self.pages[0] == self.pages[1] && self.rows[0] == self.rows[1]
    }
    pub fn text(&self) -> String {
        format!("見出し {}/{} ・明細 {}/{}", self.pages[0], self.pages[1], self.rows[0], self.rows[1])
    }
}

/// 聞いた答えを、全部の行ぶん
pub(super) fn ask<T, C: FromIterator<T>>(conn: &Connection, sql: &str, given: impl Params, row: impl FnMut(&Row) -> rusqlite::Result<T>) -> Done<C> {
    let read = || conn.prepare(sql)?.query_map(given, row)?.collect::<rusqlite::Result<C>>();
    read().map_err(why)
}

pub(super) fn tables(conn: &Connection) -> Done<BTreeSet<String>> {
    ask(conn, "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'", [], |r| r.get(0))
}

/// 見出しと明細の表を用意する。足りない列は足す
pub(super) fn ensure(conn: &Connection, line: &str) -> Done<[(String, Paged); 2]> {
    let (head, detail) = (format!("{HEADS}{line}"), format!("{DETAILS}{line}"));
    let made = || {
        create(conn, &head, &HEADER, &HEADER[..4])?;
        create(conn, &detail, &DETAIL, &DETAIL[..5])?;
        add_columns(conn, &detail, &DETAIL)?;
        Ok((Paged::read(conn, &head)?, Paged::read(conn, &detail)?))
    };
    made().map(|(h, d)| [(head.clone(), h), (detail.clone(), d)]).map_err(why)
}

/// 表から、ラインの行をどう読むか
#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// 見出しの行と、保存日時
    Saved,
    /// 見出しの行
    Plain,
    /// 明細のあるページ
    Distinct,
    /// 明細のあるページと、行数
    Count,
}

/// ラインの行の、日付・直・ページ(と、もう1つの値)
fn places(conn: &Connection, line: &str, table: &str, page: &Paged, look: Look) -> Done<Vec<(Place, Value)>> {
    let key = format!("\"報告日\", \"直\", {}", page.sql());
    let (head, more, tail) = match look {
        Look::Saved => ("", ", \"保存日時\"", String::new()),
        Look::Plain => ("", ", NULL", String::new()),
        Look::Distinct => ("DISTINCT ", ", NULL", String::new()),
        Look::Count => ("", ", COUNT(*)", format!(" GROUP BY {key}")),
    };
    let sql = format!("SELECT {head}{key}{more} FROM {} WHERE \"ライン\"=?{tail}", quote(table));
    ask(conn, &sql, [line], |r| {
        let at = |i: usize| r.get_ref(i).map(raw);
        Ok(((text_of(&at(0)?), text_of(&at(1)?), Num::of(&at(2)?)), at(3)?))
    })
}

/// 正規の表にあるページと、その保存日時
pub(super) fn saved_pages(conn: &Connection, line: &str, tables: &BTreeSet<String>) -> Done<BTreeMap<Place, String>> {
    let mut found = BTreeMap::new();
    for (prefix, look) in [(HEADS, Look::Saved), (DETAILS, Look::Distinct)] {
        let table = format!("{prefix}{line}");
        if !tables.contains(&table) {
            continue;
        }
        let page = Paged::read(conn, &table).map_err(why)?;
        for (key, saved) in places(conn, line, &table, &page, look)? {
            if look == Look::Saved {
                found.insert(key, text_of(&saved));
            } else {
                found.entry(key).or_default();
            }
        }
    }
    Ok(found)
}

/// 書いたあとの、ページごとの (見出しの数, 明細の行数)
pub(super) fn written(conn: &Connection, line: &str, [head, detail]: &[(String, Paged); 2]) -> Done<BTreeMap<Place, (i64, i64)>> {
    let mut out: BTreeMap<Place, (i64, i64)> = BTreeMap::new();
    for (key, _) in places(conn, line, &head.0, &head.1, Look::Plain)? {
        out.entry(key).or_default().0 += 1;
    }
    for (key, n) in places(conn, line, &detail.0, &detail.1, Look::Count)? {
        out.entry(key).or_default().1 += if let Value::Int(n) = n { n } else { 0 };
    }
    Ok(out)
}

/// 1ページを、明細・見出しの順に消す
pub(super) fn wipe(conn: &Connection, line: &str, key: &Place, pages: &[(String, Paged); 2]) -> Done<()> {
    let values = [Value::Text(key.0.clone()), Value::Text(line.into()), Value::Text(key.1.clone()), key.2.value()];
    for (table, page) in pages.iter().rev() {
        conn.execute(&format!("DELETE FROM {} WHERE {}", quote(table), page.key()), params_from_iter(&values)).map_err(why)?;
    }
    Ok(())
}

/// 前の表の中身
#[derive(Default)]
struct Old {
    heads: BTreeMap<Place, Cells>,
    details: BTreeMap<Place, Vec<(Num, Cells)>>,
    saved: BTreeMap<Place, String>,
    others: usize,
    doubled: usize,
    dropped: BTreeSet<String>,
}

fn cell(row: &Cells, name: &str) -> Value {
    row.get(name).cloned().unwrap_or(Value::Null)
}

fn read_rows(conn: &Connection, table: &str) -> Done<(Vec<String>, Vec<Cells>)> {
    let have = columns(conn, table).map_err(why)?;
    let rows = ask(conn, &format!("SELECT * FROM {}", quote(table)), [], |r| {
        let mut row = Cells::new();
        for (i, name) in have.iter().enumerate() {
            let value = raw(r.get_ref(i)?);
            if !PAGES.contains(&name.as_str()) {
                row.insert(name.clone(), value);
            } else if value != Value::Null {
                row.entry(PAGE.into()).or_insert(value);
            }
        }
        Ok(row)
    })?;
    Ok((have, rows))
}

fn read_old(conn: &Connection, d: &LineName, tables: &BTreeSet<String>) -> Done<Old> {
    let mut out = Old::default();
    for (prefix, known) in [(HEADS, &HEADER[..]), (DETAILS, &DETAIL[..])] {
        let table = format!("{prefix}{}", d.old);
        if !tables.contains(&table) {
            continue;
        }
        let (have, rows) = read_rows(conn, &table)?;
        out.dropped.extend(have.into_iter().filter(|c| !known.contains(&c.as_str()) && !PAGES.contains(&c.as_str())));
        for row in rows {
            if same(&text_of(&cell(&row, "ライン"))) != d.old {
                out.others += 1;
                continue;
            }
            let key = (text_of(&cell(&row, "報告日")), text_of(&cell(&row, "直")), Num::of(&cell(&row, PAGE)));
            if prefix == HEADS {
                out.saved.insert(key.clone(), text_of(&cell(&row, "保存日時")));
                out.heads.insert(key, row);
                continue;
            }
            out.saved.entry(key.clone()).or_default();
            let (number, rows) = (Num::of(&cell(&row, "行番号")), out.details.entry(key).or_default());
            if rows.iter().any(|r| r.0 == number) {
                out.doubled += 1;
            } else {
                rows.push((number, row));
            }
        }
    }
    Ok(out)
}

/// ページごとの扱い
type Plan = BTreeMap<Place, &'static str>;

fn decide(old: &BTreeMap<Place, String>, new: &BTreeMap<Place, String>, copied: &BTreeMap<Place, String>) -> Plan {
    let mut plan = Plan::new();
    for (key, saved) in old {
        let mine = copied.get(key);
        plan.insert(key.clone(), match new.get(key) {
            None => if mine.is_some() { DELETED_HERE } else { COPY },
            Some(now) if mine == Some(now) => if mine == Some(saved) { SAME } else { RECOPY },
            Some(_) => KEEP,
        });
    }
    for (key, mine) in copied.iter().filter(|(k, _)| !old.contains_key(*k)) {
        if new.get(key) == Some(mine) {
            plan.insert(key.clone(), GONE);
        }
    }
    plan
}

fn keys<'a>(plan: &'a Plan, kinds: &'a [&str]) -> impl Iterator<Item = &'a Place> {
    kinds.iter().flat_map(move |kind| plan.iter().filter(move |p| p.1 == kind).map(|p| p.0))
}

/// ラインごとの結果
struct Line {
    name: &'static LineName,
    found: bool,
    old_pages: usize,
    counts: Map<String, J>,
    others: usize,
    doubled: usize,
    dropped: Vec<String>,
    checked: String,
    error: String,
    notes: Vec<String>,
}

impl Line {
    fn new(name: &'static LineName) -> Self {
        Self { name, found: false, old_pages: 0, counts: Map::new(), others: 0, doubled: 0, dropped: Vec::new(), checked: String::new(), error: String::new(), notes: Vec::new() }
    }
    fn tables(&self) -> String {
        format!("{HEADS}{} → {HEADS}{}", self.name.old, self.name.official)
    }
    fn json(&self) -> J {
        json!({"official": self.name.official, "old": self.name.old, "found": self.found, "tables": self.tables(), "old_pages": self.old_pages, "counts": self.counts, "other_rows": self.others,
            "duplicates": self.doubled, "dropped_columns": self.dropped, "checked": self.checked, "error": self.error, "notes": self.notes})
    }
}

fn survey_line(conn: &Connection, d: &'static LineName, tables: &BTreeSet<String>) -> Done<(Line, Old, Plan)> {
    let mut out = Line::new(d);
    out.found = [HEADS, DETAILS].iter().any(|p| tables.contains(&format!("{p}{}", d.old)));
    let old = if out.found { read_old(conn, d, tables)? } else { Old::default() };
    let mut copied = BTreeMap::new();
    if tables.contains(TRACK) {
        let sql = format!("SELECT \"報告日\", \"直\", \"ページ\", \"保存日時\" FROM {} WHERE \"ライン\"=?", quote(TRACK));
        copied = ask(conn, &sql, [d.official], |r| {
            let at = |i: usize| r.get_ref(i).map(raw);
            Ok(((text_of(&at(0)?), text_of(&at(1)?), Num::of(&at(2)?)), text_of(&at(3)?)))
        })?;
    }
    let plan = decide(&old.saved, &saved_pages(conn, d.official, tables)?, &copied);
    let count = |kind: &str| plan.values().filter(|k| **k == kind).count();
    out.old_pages = old.saved.len();
    out.counts = KINDS.iter().map(|k| (k.to_string(), json!(count(k)))).collect();
    (out.others, out.doubled, out.dropped) = (old.others, old.doubled, old.dropped.iter().cloned().collect());
    if old.others > 0 {
        out.notes.push(format!("前の表にライン列が「{}」でない行が {} 行あります(写していません)", d.old, old.others));
    }
    if old.doubled > 0 {
        out.notes.push(format!("同じページ・行番号の明細が {} 行重なっていました(先の行を写しました)", old.doubled));
    }
    if !out.dropped.is_empty() {
        out.notes.push(format!("このツールの表に無い列は写していません: {}", out.dropped.join("・")));
    }
    if count(KEEP) > 0 {
        out.notes.push(format!("{}ページは正規の表にこのツールで書いた分があるので、写していません(このツールの分を残します)", count(KEEP)));
    }
    Ok((out, old, plan))
}

fn converted<'a>(row: &Cells, columns: &[&'a str], official: &str) -> Vec<(&'a str, Value)> {
    columns.iter().map(|c| (*c, match *c {
        "ライン" => Value::Text(official.into()),
        PAGE | "行番号" => Num::of(&cell(row, c)).value(),
        c => cell(row, c),
    })).collect()
}

fn write(conn: &Connection, d: &LineName, old: &Old, plan: &Plan, now: &str) -> Done<Check> {
    let pages = ensure(conn, d.official)?;
    create(conn, TRACK, &TRACK_COLUMNS, &TRACK_COLUMNS[..4]).map_err(why)?;
    for key in keys(plan, &[RECOPY, GONE]) {
        wipe(conn, d.official, key, &pages)?;
    }
    let text = |t: &str| Value::Text(t.into());
    let place = |key: &Place| vec![text(d.official), text(&key.0), text(&key.1), key.2.value()];
    for key in keys(plan, &[GONE]) {
        let sql = format!("DELETE FROM {} WHERE {}=?", quote(TRACK), names(&TRACK_COLUMNS[..4], "=? AND "));
        conn.execute(&sql, params_from_iter(place(key))).map_err(why)?;
    }
    let mut expected = Counts::new();
    for key in keys(plan, &[COPY, RECOPY]) {
        let (head, rows) = (old.heads.get(key), old.details.get(key).map_or(&[][..], Vec::as_slice));
        if let Some(head) = head {
            pages[0].1.insert(conn, &pages[0].0, &converted(head, &HEADER, d.official)).map_err(why)?;
        }
        for (_, row) in rows {
            pages[1].1.insert(conn, &pages[1].0, &converted(row, &DETAIL, d.official)).map_err(why)?;
        }
        let mut values = place(key);
        values.extend([text(d.old), text(old.saved.get(key).map_or("", String::as_str)), text(now)]);
        let sql = format!("INSERT OR REPLACE INTO {} ({}) VALUES (?, ?, ?, ?, ?, ?, ?)", quote(TRACK), names(&TRACK_COLUMNS, ", "));
        conn.execute(&sql, params_from_iter(values)).map_err(why)?;
        expected.insert(key.clone(), (head.is_some(), rows.len() as i64));
    }
    let found = if expected.is_empty() { BTreeMap::new() } else { written(conn, d.official, &pages)? };
    Ok(Check::of(&expected, &found.into_iter().map(|(k, n)| (k, (n.0 > 0, n.1))).collect()))
}

fn unknown_tables(tables: &BTreeSet<String>) -> Vec<&String> {
    let known = |name: &str| DEFINITIONS.iter().any(|d| d.official == name || d.old == name);
    tables.iter().filter(|t| [HEADS, DETAILS].iter().any(|p| t.strip_prefix(p).is_some_and(|n| !known(n)))).collect()
}

/// 前の名前と正規の名前が違うライン
fn renamed() -> impl Iterator<Item = &'static LineName> {
    DEFINITIONS.iter().filter(|d| d.old != d.official)
}

/// 結果
struct Report {
    dry_run: bool,
    path: String,
    lines: Vec<Line>,
    unknown: Vec<String>,
    error: String,
    at: String,
}

impl Report {
    fn message(&self) -> String {
        if !self.error.is_empty() {
            return self.error.clone();
        }
        let total = |kind: &str| self.lines.iter().filter_map(|l| l.counts.get(kind)?.as_u64()).sum::<u64>();
        let (head, verb) = if self.dry_run { ("書かずに試しました", "写すページ") } else { ("コンバートしました", "写したページ") };
        let mut text = format!("{head}: {verb} {}・写し直し {}・写し済み {}", total(COPY), total(RECOPY), total(SAME));
        for (name, kind) in [("このツールの分(残す)", KEEP), ("VBA で消した", GONE)] {
            if total(kind) > 0 {
                text += &format!("・{name} {}", total(kind));
            }
        }
        let failed: Vec<&str> = self.lines.iter().filter(|l| !l.error.is_empty()).map(|l| l.name.official).collect();
        if !failed.is_empty() {
            text += &format!("(できなかったライン: {})", failed.join("・"));
        }
        text
    }
    /// 答えの番号と中身
    fn answer(&self) -> (u16, J) {
        let ok = self.error.is_empty() && self.lines.iter().all(|l| l.error.is_empty());
        let body = json!({"dry_run": self.dry_run, "ok": ok, "message": self.message(), "path": self.path, "at": self.at, "error": self.error, "kinds": KINDS,
            "lines": self.lines.iter().map(Line::json).collect::<Vec<_>>(), "unknown_tables": self.unknown, "same_name": DEFINITIONS.iter().filter(|d| d.old == d.official).map(|d| d.official).collect::<Vec<_>>()});
        (if ok { 200 } else if self.error.is_empty() { 207 } else { 409 }, body)
    }
}

/// `Path.is_file()`。届かなければ、そのわけ
pub(super) fn is_file(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(found) => Ok(found.is_file()),
        Err(e) if pyos::is_missing(&e) => Ok(false),
        Err(e) => Err(pyos::error_text(&e, path)),
    }
}

impl Desk {
    fn rename_target(&self) -> Result<PathBuf, String> {
        let path = self.conf.access_db();
        if !is_sqlite(&path) {
            return Err(format!("日報データが Access のファイルです({})。コンバートは sqlite3 のときだけ使えます", file_name(&path)));
        }
        match is_file(&path) {
            Ok(true) => Ok(path),
            Ok(false) => Err(format!("共有の日報データが見つかりません: {}", path.display())),
            Err(e) => Err(format!("共有の日報データに届きません: {e}")),
        }
    }

    fn rename_report(&self, dry_run: bool, now: NaiveDateTime) -> Report {
        Report { dry_run, path: self.conf.access_db().display().to_string(), lines: Vec::new(), unknown: Vec::new(), error: String::new(), at: now.format("%Y-%m-%dT%H:%M:%S").to_string() }
    }

    /// 書かずに試す
    pub(super) fn rename_survey(&self, now: NaiveDateTime) -> J {
        let mut report = self.rename_report(true, now);
        let path = match self.rename_target() {
            Ok(path) => path,
            Err(e) => {
                report.error = e;
                return report.answer().1;
            }
        };
        let mut look = || -> Done<()> {
            let conn = self.copier.open(&path)?;
            let tables = tables(&conn)?;
            report.unknown = unknown_tables(&tables).into_iter().cloned().collect();
            for d in renamed() {
                report.lines.push(survey_line(&conn, d, &tables)?.0);
            }
            Ok(())
        };
        if let Err(e) = look() {
            log::error(NAME, &format!("コンバートを試せませんでした\n{e}"));
            report.error = format!("共有の日報データを読めませんでした: {e}");
        }
        report.answer().1
    }

    pub(super) fn rename_run(&self, now: NaiveDateTime) -> Done<(u16, J)> {
        let mut report = self.rename_report(false, now);
        let path = match self.rename_target() {
            Ok(path) => path,
            Err(e) => {
                report.error = e;
                return Ok(report.told());
            }
        };
        let conn = match open_rw(&path, false, None, BUSY) {
            Ok(conn) => conn,
            Err(e) => {
                report.error = format!("{} を開けません: {e}", file_name(&path));
                return Ok(report.told());
            }
        };
        report.unknown = unknown_tables(&tables(&conn)?).into_iter().cloned().collect();
        for d in renamed() {
            let mut line = Line::new(d);
            let mut work = || -> Done<()> {
                let mut deal = Write::new(&conn);
                deal.begin().map_err(why)?;
                let tables = tables(&conn)?;
                let (found, old, plan) = survey_line(&conn, d, &tables)?;
                line = found;
                if keys(&plan, &[COPY, RECOPY, GONE]).next().is_some() {
                    let check = write(&conn, d, &old, &plan, &report.at)?;
                    line.checked = check.text();
                    if !check.ok() {
                        return Err(format!("写した数が合いません({})", check.text()));
                    }
                }
                deal.commit().map_err(why)
            };
            if let Err(e) = work() {
                log::error(NAME, &format!("コンバートできませんでした line={}\n{e}", d.official));
                line.error = format!("{e}(このラインは書いていません)");
            }
            log::info(NAME, &format!("コンバート {}: {} {}", line.tables(), py_repr(&J::Object(line.counts.clone())), if line.error.is_empty() { &line.checked } else { &line.error }));
            report.lines.push(line);
        }
        Ok(report.told())
    }
}

impl Report {
    /// 記録に残して、答える
    fn told(&self) -> (u16, J) {
        log::info("nippou.app.routes.settings", &format!("コンバート: {}", self.message()));
        self.answer()
    }
}
