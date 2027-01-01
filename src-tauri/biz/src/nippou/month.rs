//! 月替わりの書き出し(元: `logic/month_roll.py` `services/month_rollover.py` `reporting/month_export.py` `services/second_output.py`)
//!
//! - 今月より前の、まだ済んでいない月を、古いものから1つずつ書き出す
//! - 3本とも書けたと確かめてから「済んだ」と覚える。**手元の日報は消さない**
//! - この端末に一部しか無いラインは書き出さない(共有の書き出しを、欠けた中身で上書きしないため)

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, NaiveDateTime};
use nippou_core::csv::{self, Month};
use nippou_core::date::Date;
use nippou_core::day::{DaySummary, ShiftSummary};
use serde_json::{json, Value as J};

use super::store::{Done, Store};
use super::{refused, text};
use crate::connection::{self, OpenError};
use crate::line_names::label;
use crate::log;
use crate::pynum::py_int;
use crate::pyos;
use crate::source_db::quote_identifier;

const NAME: &str = "nippou.services.month_rollover";
const COPY_NAME: &str = "nippou.reporting.csv_export";
/// 2つ目の出力先の、月の書き出しを入れるフォルダ
const MONTHLY_FOLDER: &str = "自動集計";
const BUSY: Duration = Duration::from_secs(10);

/// 書き出す月があるか、無ければなぜか
#[derive(Clone)]
struct Decision {
    due: bool,
    month: Option<Month>,
    reason: String,
}

fn words(m: Month) -> String {
    format!("{}年{}月", m.year, m.month)
}

impl Decision {
    fn label(&self) -> String {
        self.month.map(words).unwrap_or_default()
    }
    fn json(&self) -> J {
        let (year, month) = self.month.map_or((0, 0), |m| (m.year, m.month));
        json!({"due": self.due, "year": year, "month": month, "label": self.label(), "reason": self.reason})
    }
}

fn decide(found: &[Month], now: Month, settled: &BTreeSet<Month>) -> Decision {
    let Some(last) = found.last() else {
        return Decision { due: false, month: None, reason: "データがありません".into() };
    };
    let past: Vec<Month> = found.iter().copied().filter(|m| *m < now).collect();
    let waiting: Vec<Month> = past.iter().copied().filter(|m| !settled.contains(m)).collect();
    if let Some(oldest) = waiting.first() {
        let more = if waiting.len() > 1 { format!("(ほかに{}か月)", waiting.len() - 1) } else { String::new() };
        return Decision { due: true, month: Some(*oldest), reason: format!("{}をまだ書き出していません{more}。今は{}です", words(*oldest), words(now)) };
    }
    let here = found.contains(&now);
    let mut reason = if here { format!("{}の途中です", words(now)) } else { format!("入っているのは{}までです", words(*last)) };
    if let Some(last) = past.last() {
        reason += &format!("({}までは書き出し済み)", words(*last));
    }
    Decision { due: false, month: Some(if here { now } else { *last }), reason }
}

fn check(store: &Store, now: NaiveDateTime) -> Done<Decision> {
    let month = Month { year: now.year() as u32, month: now.month() };
    Ok(decide(&store.month_keys()?, month, &store.settled_months()?))
}

/// 1ラインの書き出し
struct Export {
    line: String,
    folder: PathBuf,
    files: [PathBuf; 3],
    shifts: usize,
    rows: usize,
}

struct Outcome {
    decision: Decision,
    exports: Vec<Export>,
    failed: bool,
    pending: bool,
    held: bool,
    /// ライン → 共有にあって手元に無いページの数
    skipped: BTreeMap<String, usize>,
    /// ライン → 共有を読めなかったわけ
    unverified: BTreeMap<String, String>,
}

fn names<'a>(lines: impl Iterator<Item = &'a String>) -> String {
    lines.map(|l| label(l, "")).collect::<Vec<_>>().join("・")
}

impl Outcome {
    fn new(decision: Decision) -> Self {
        Self { decision, exports: Vec::new(), failed: false, pending: false, held: false, skipped: BTreeMap::new(), unverified: BTreeMap::new() }
    }

    fn message(&self) -> String {
        let label = self.decision.label();
        if !self.decision.due {
            return format!("月替わりではありません（{}）", self.decision.reason);
        }
        if self.held {
            return format!("{label} の書き出しは見送りました ── その月の直に、まだ共有へ送っていないものがあります(送り終えたあとの共有へ保存で書き出します)");
        }
        let notes: Vec<String> = [self.skipped_text(), self.unverified_text()].into_iter().filter(|t| !t.is_empty()).collect();
        let Some(first) = self.exports.first() else {
            return match notes.is_empty() {
                true => format!("{label}: 書き出すデータがありませんでした"),
                false => format!("{label}: {}", notes.join("\n")),
            };
        };
        let rows: usize = self.exports.iter().map(|e| e.rows).sum();
        let mut head = format!("{label} を書き出しました（{}ライン / {rows}行）\n{}", self.exports.len(), parent(&first.folder).display());
        for note in notes {
            head += &format!("\n{note}");
        }
        if self.failed {
            return format!("{head}\n**書き出しが途中で終わりました。**書き出し先に届いているか確かめてください");
        }
        let tail = if self.pending { "。共有へ送っていないページが残っています" } else { "" };
        format!("{head}\n手元のデータはそのまま残ります(消しません){tail}")
    }

    fn skipped_text(&self) -> String {
        if self.skipped.is_empty() {
            return String::new();
        }
        format!("{} はこの端末では書き出しません ── この端末にはその月の一部しか無く(共有にある{}ページが手元にありません)、書き出すと共有の月の書き出しからそのぶんが消えるためです。書き出しはそのラインの端末が行います",
                names(self.skipped.keys()), self.skipped.values().sum::<usize>())
    }

    fn unverified_text(&self) -> String {
        let Some(why) = self.unverified.values().next() else {
            return String::new();
        };
        format!("{} は、共有の日報データを読めなかったので今回は書き出していません(この端末にその月の全部があるか確かめられないため。次の共有へ保存でやり直します: {why})", names(self.unverified.keys()))
    }

    fn json(&self) -> J {
        let show = |p: &Path| json!(p.display().to_string());
        let exports: Vec<J> = self.exports.iter().map(|e| {
            let (year, month) = self.decision.month.map_or((0, 0), |m| (m.year, m.month));
            json!({"year": year, "month": month, "line": e.line, "folder": show(&e.folder), "files": e.files.iter().map(|p| show(p)).collect::<Vec<_>>(),
                   "shifts": e.shifts, "rows": e.rows, "label": format!("{} {}", self.decision.label(), e.line)})
        }).collect();
        json!({"decision": self.decision.json(), "ran": !self.exports.is_empty(), "exports": exports, "failed": self.failed, "pending": self.pending, "held": self.held,
               "skipped": self.skipped, "unverified": self.unverified, "message": self.message()})
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// 共有の日報データの場所と、この端末のこと
struct Scene<'a> {
    /// この端末のライン。決まっていなければ空
    own: &'a str,
    shared: PathBuf,
    /// 共有の置き場所が決めてあるか(決めていなければ、共有と見比べない)
    placed: bool,
    /// ラインの表の名前(`{line}` にラインが入る)
    table: &'a str,
}

impl<'a> Scene<'a> {
    fn read(given: &'a J) -> Self {
        Self { own: text(given, "own"), shared: text(given, "shared").into(), placed: given["placed"] == true, table: text(given, "table") }
    }

    fn table_of(&self, line: &str) -> String {
        let safe: String = crate::pynum::strip(line).chars().map(|c| match c {
            '[' => '(',
            ']' => ')',
            '.' | '!' | '`' => '_',
            c => c,
        }).collect();
        self.table.replace("{line}", if safe.is_empty() { "Unknown" } else { &safe })
    }

    /// 共有にある、その月のページ。見比べる相手が無ければ `None`
    fn shared_pages(&self, line: &str, month: Month) -> Done<Option<BTreeSet<(String, String, i64)>>> {
        let sqlite = self.shared.extension().is_some_and(|e| ["sqlite3", "db"].iter().any(|s| e.eq_ignore_ascii_case(s)));
        if !sqlite {
            return Ok(None);
        }
        match connection::file_state(&self.shared) {
            Err(_) if !self.placed => return Ok(None),
            Err(e) => return Err(e.to_string()),
            Ok(false) => return Ok(None),
            Ok(true) => {}
        }
        let read = || -> Result<BTreeSet<_>, OpenError> {
            let conn = connection::open_rw(&self.shared, false, None, BUSY)?;
            let table = self.table_of(line);
            let mut found = BTreeSet::new();
            if conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?", [&table], |r| r.get::<_, i64>(0))? == 0 {
                return Ok(found);
            }
            let table = quote_identifier(&table);
            // 頁の列は、前の版では「ページ」だった。両方ある表もある
            let mut columns = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let pages: Vec<String> = columns.query_map([], |r| r.get::<_, String>(1))?.filter_map(Result::ok).filter(|c| c == "頁" || c == "ページ").map(|c| quote_identifier(&c)).collect();
            let page = match pages.as_slice() {
                [] => quote_identifier("頁"),
                [one] => one.clone(),
                more => format!("COALESCE({})", more.join(", ")),
            };
            let mut st = conn.prepare(&format!("SELECT \"報告日\", \"直\", {page} FROM {table} WHERE \"報告日\" LIKE ?"))?;
            let mut rows = st.query([format!("{}%", words(month))])?;
            while let Some(r) = rows.next()? {
                let date = shown(r.get_ref(0)?);
                if Date::parse(&date).is_none_or(|d| Month::of(d) != month) {
                    continue;
                }
                if let Some(page) = whole(r.get_ref(2)?) {
                    found.insert((date, shown(r.get_ref(1)?), page));
                }
            }
            Ok(found)
        };
        read().map(Some).map_err(|e| {
            log::warn(NAME, &format!("月替わり: 共有の日報データを確かめられませんでした: {e}"));
            format!("共有の日報データを読めませんでした: {e}")
        })
    }
}

/// Python の `str(値)`
fn shown(v: rusqlite::types::ValueRef) -> String {
    use rusqlite::types::ValueRef::*;
    match v {
        Null => "None".into(),
        Integer(n) => n.to_string(),
        Real(v) => crate::pynum::repr(v),
        Text(t) => String::from_utf8_lossy(t).into_owned(),
        Blob(_) => String::new(),
    }
}

/// Python の `int(値)`。整数にできなければ `None`
fn whole(v: rusqlite::types::ValueRef) -> Option<i64> {
    use rusqlite::types::ValueRef::*;
    match v {
        Integer(n) => Some(n),
        Real(v) if v.is_finite() => Some(v as i64),
        Text(t) => py_int(std::str::from_utf8(t).ok()?),
        _ => None,
    }
}

/// その月の、ラインごとの様子
struct Lines {
    ready: Vec<String>,
    skipped: BTreeMap<String, usize>,
    unverified: BTreeMap<String, String>,
}

/// この端末で書き出してよいラインに分ける
fn sort_out(store: &Store, scene: &Scene, month: Month) -> Done<Lines> {
    let mut mine: BTreeMap<String, BTreeSet<(String, String, i64)>> = BTreeMap::new();
    for p in store.month_pages(month)? {
        mine.entry(p.line).or_default().insert((p.report_date, p.shift, p.page));
    }
    let mut out = Lines { ready: Vec::new(), skipped: BTreeMap::new(), unverified: BTreeMap::new() };
    for (line, have) in mine {
        if line == scene.own {
            out.ready.push(line);
            continue;
        }
        match scene.shared_pages(&line, month) {
            Err(why) => {
                log::warn(NAME, &format!("月替わり: {line} の {} は共有の日報データを読めなかったので、今回は書き出しません: {why}", words(month)));
                out.unverified.insert(line, why);
            }
            Ok(Some(shared)) if shared.difference(&have).next().is_some() => {
                let missing = shared.difference(&have).count();
                log::warn(NAME, &format!("月替わり: {line} の {} はこの端末に一部しか無いので書き出しません(共有にあって手元に無いページ {missing})", words(month)));
                out.skipped.insert(line, missing);
            }
            Ok(_) => out.ready.push(line),
        }
    }
    Ok(out)
}

fn range(month: Month) -> (Date, Date) {
    let day = |day| Date { year: month.year, month: month.month, day };
    (day(1), day(31))
}

/// 1ラインの月の3本と説明を書く
fn write(store: &Store, month: Month, line: &str, base: &Path) -> Done<Export> {
    let (start, end) = range(month);
    let reports = store.reports_between(start, end, line)?;
    let mut days: Vec<DaySummary> = Vec::new();
    for (date, shift) in &reports {
        match days.last_mut() {
            Some(day) if day.date == *date => day.shifts.push(shift.clone()),
            _ => days.push(DaySummary { date: *date, line: line.into(), shifts: vec![shift.clone()], excluded_pages: 0 }),
        }
    }
    let mut files = csv::month_files(&days, month, line);
    // 同じ日が2通りの書き方(`8月1日` と `8月01日`)で入っているときは、明細をページの順に混ぜる
    if reports.windows(2).any(|w| w[0].0 == w[1].0 && w[0].1.shift == w[1].1.shift) {
        files.detail = csv::month_files(&woven(&days), month, line).detail;
        // 停止集計は直をまとめたまま、先に出てくる明細の順
        for day in &mut days {
            for group in day.shifts.chunk_by_mut(|a, b| a.shift == b.shift) {
                group.sort_by_key(|s| s.lots.iter().map(|l| (l.page, l.row_no)).min().unwrap_or((u32::MAX, 0)));
            }
        }
        files.stops = csv::month_files(&days, month, line).stops;
    }
    let paths = csv::month_paths(base, month, line);
    let folder = parent(&paths.aggregate).to_path_buf();
    let put = |path: &Path, body: &[u8]| std::fs::write(path, body).map_err(|e| pyos::error_text(&e, path));
    std::fs::create_dir_all(&folder).map_err(|e| pyos::error_text(&e, &folder))?;
    put(&paths.aggregate, &files.aggregate)?;
    put(&paths.stops, &files.stops)?;
    put(&paths.detail, &files.detail)?;
    if std::fs::read(&paths.legend).ok().as_deref() != Some(&files.legend) {
        put(&paths.legend, &files.legend)?;
    }
    let rows = reports.iter().map(|(_, s)| s.lots.len()).sum();
    Ok(Export { line: line.into(), folder, files: [paths.aggregate, paths.stops, paths.detail], shifts: reports.len(), rows })
}

/// 同じ日・同じ直の明細を、ページ → 行 の順に並べ直した形(明細の CSV にだけ使う)
fn woven(days: &[DaySummary]) -> Vec<DaySummary> {
    days.iter().map(|day| {
        let mut shifts: Vec<ShiftSummary> = Vec::new();
        for group in day.shifts.chunk_by(|a, b| a.shift == b.shift) {
            let mut lots: Vec<(&ShiftSummary, _)> = group.iter().flat_map(|s| s.lots.iter().map(move |lot| (s, lot))).collect();
            lots.sort_by_key(|(_, lot)| (lot.page, lot.row_no));
            shifts.extend(lots.into_iter().map(|(s, lot)| ShiftSummary { lots: vec![lot.clone()], ..s.clone() }));
        }
        DaySummary { shifts, ..day.clone() }
    }).collect()
}

/// その月を `base` へ書き出す。**手元は消さない**
fn run(store: &Store, scene: &Scene, base: &Path, decision: Decision) -> Done<Outcome> {
    let mut out = Outcome::new(decision);
    let (true, Some(month)) = (out.decision.due, out.decision.month) else {
        return Ok(out);
    };
    let lines = sort_out(store, scene, month)?;
    (out.skipped, out.unverified) = (lines.skipped, lines.unverified);
    for line in &lines.ready {
        out.exports.push(write(store, month, line, base)?);
    }
    if out.exports.is_empty() {
        return Ok(out);
    }
    if !out.exports.iter().flat_map(|e| &e.files).all(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0)) {
        log::error(NAME, &format!("月替わりの書き出しが途中で終わりました: {}", out.decision.label()));
        out.failed = true;
        return Ok(out);
    }
    out.pending = store.month_has_pending(month)?;
    log::info(NAME, &format!("月替わり: {} を書き出しました({}ライン)。手元はそのまま", out.decision.label(), out.exports.len()));
    Ok(out)
}

/// 2つ目の出力先の「自動集計」へ、同じ月を。答えは `{copies, held, ok}`
fn second(store: &Store, scene: &Scene, extras: &[PathBuf], first: &Outcome) -> Done<J> {
    let none = |held: Vec<String>| json!({"copies": [], "ok": held.is_empty(), "held": held});
    let Some(month) = first.decision.month.filter(|_| !first.exports.is_empty() && !extras.is_empty()) else {
        return Ok(none(Vec::new()));
    };
    if store.month_has_pending(month)? {
        return Ok(none(vec![format!("{}のぶん", words(month))]));
    }
    let mut ok = true;
    let copies: Vec<J> = extras.iter().map(|base| {
        let monthly = base.join(MONTHLY_FOLDER);
        let done = run(store, scene, &monthly, named(month)).and_then(|r| if r.failed { Err("書き出しが途中で終わりました".to_string()) } else { Ok(r) });
        let (place, error) = match done {
            Ok(r) => (r.exports.first().map_or(monthly.as_path(), |e| parent(&e.folder)).display().to_string(), String::new()),
            Err(why) => {
                log::error(COPY_NAME, &format!("集計CSVを2つ目の出力先へ書けませんでした: {}: {why}", base.display()));
                ok = false;
                (String::new(), why)
            }
        };
        json!({"dir": base.display().to_string(), "where": place, "ok": error.is_empty(), "error": error})
    }).collect();
    Ok(json!({"copies": copies, "held": [], "ok": ok}))
}

/// 月を指定した書き出し
fn named(month: Month) -> Decision {
    Decision { due: true, month: Some(month), reason: format!("{}を指定", words(month)) }
}

/// 済んだと覚えてよければ覚える。覚えたら `true`(次の月へ進む)
fn settle(store: &Store, out: &Outcome, second_ok: bool, now: NaiveDateTime) -> Done<bool> {
    let Some(month) = out.decision.month.filter(|_| out.decision.due) else {
        return Ok(false);
    };
    let nothing_here = out.exports.is_empty() && !out.skipped.is_empty() && !out.failed && out.unverified.is_empty();
    if nothing_here {
        log::info(NAME, &format!("月替わり: {} はこの端末で書くラインが無いので済んだと覚えます({})", out.decision.label(), out.skipped.keys().cloned().collect::<Vec<_>>().join("・")));
    } else if out.exports.is_empty() || out.failed || out.pending || !out.unverified.is_empty() || !second_ok {
        return Ok(false);
    }
    store.mark_rolled(month, now)?;
    Ok(true)
}

// ------------------------------------------------------------------
// 頼まれ方
// ------------------------------------------------------------------
fn store_of(given: &J) -> Done<Store> {
    let places: Vec<&Path> = given["places"].as_array().into_iter().flatten().filter_map(J::as_str).map(Path::new).collect();
    Store::open(places.iter().find(|p| p.is_file()).or(places.last()).copied().unwrap_or(Path::new("")))
}

fn month_of(given: &J) -> Option<Month> {
    let n = |i: usize| given["month"][i].as_u64().and_then(|n| u32::try_from(n).ok());
    Some(Month { year: n(0)?, month: n(1)? })
}

fn target(store: &Store, given: &J, now: NaiveDateTime) -> Done<Decision> {
    month_of(given).map_or_else(|| check(store, now), |m| Ok(named(m)))
}

/// 月が替わっているか。何もしない
pub fn check_for(given: &J, now: NaiveDateTime) -> Done<J> {
    Ok(check(&store_of(given)?, now)?.json())
}

/// これから書き出す月と、この端末で書き出すライン(その前に、日報が足りない集計を作る)
pub fn plan(given: &J, now: NaiveDateTime) -> Done<J> {
    let store = store_of(given)?;
    let decision = target(&store, given, now)?;
    let mut lines = Vec::new();
    if let Some(month) = decision.month.filter(|_| decision.due) {
        // 書き出さないわけは、このあとの書き出しで記録に残す
        lines = log::with(Arc::new(|_, _, _| ()), || sort_out(&store, &Scene::read(given), month))?.ready;
    }
    Ok(json!({"decision": decision.json(), "lines": lines}))
}

/// 1か月ぶん書き出す。答えは `{result, second, settled}`。書けなければ `{failed: わけ}`
pub fn run_for(given: &J, now: NaiveDateTime) -> Done<J> {
    let store = store_of(given)?;
    let scene = Scene::read(given);
    let extras: Vec<PathBuf> = given["extras"].as_array().into_iter().flatten().filter_map(J::as_str).map(PathBuf::from).collect();
    let work = || -> Done<J> {
        let decision = target(&store, given, now)?;
        if let Some(month) = decision.month.filter(|_| decision.due && given["hold"] == true) {
            if store.month_has_pending(month)? {
                log::info(NAME, &format!("月替わり: {} に未送信の直があるので、書き出しを見送ります", decision.label()));
                let held = Outcome { held: true, ..Outcome::new(decision) };
                return Ok(json!({"result": held.json(), "second": J::Null, "settled": false}));
            }
        }
        let out = run(&store, &scene, Path::new(text(given, "base")), decision)?;
        let other = second(&store, &scene, &extras, &out)?;
        let settled = settle(&store, &out, other["ok"] == true, now)?;
        Ok(json!({"result": out.json(), "second": other, "settled": settled}))
    };
    Ok(work().unwrap_or_else(refused))
}
