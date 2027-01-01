//! グラフと、直の終わりの確かめの道。元: `app/routes/graph.py` `logic/shift_review.py` `logic/shift_closing.py`

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::NaiveDate;
use nippou_core::date::Date;
use serde_json::{json, Map, Value as J};

use super::agg_doors::{bad_date, cannot_write, checked_span, month_start, sent, span, Lost};
use super::conf::{playable, WARN_MINUTES};
use super::doors::{refuse, say, Out, Req, Way};
use super::entry::checks::{self, Ask};
use super::entry::clock::date_text;
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::lots::day_of;
use super::send::VIA_AUTO_CLOSE;
use super::store::{Done, Key};
use super::summary::{from_chrono, Reading, Stop};
use super::{daily, text, view};
use crate::log;
use crate::line_names::label;
use crate::pyjson::{py_str, truthy};
use crate::pynum::strip;
use crate::pyos::file_name;
use crate::pytime::iso_date;

const GRAPH: &str = "nippou.app.routes.graph";
const WARN: &str = "warn";
const END: &str = "end";
const AUTO: &str = "auto";
const AUTO_FAIL: &str = "autofail";
const LEGEND: &str = "CSVの読み方.txt";
const GUIDE: &str = "計算内容.csv";
const DAILY_RESULT: &str = "daily_result";
/// 直の終わりの確かめに並べる札
const FIGURES: [&str; 7] = ["today_weight", "today_count", "today_rate", "today_stop", "today_operating", "today_productivity", "cumulative_count"];
const STOPS: [&str; 3] = ["stop_kinds", "stop_items", "shift_stop"];

pub(super) const WAYS: &[Way] = &[
    ("GET", "/graph", Nippou::graph_page),
    ("POST", "/api/graph/dashboard", Nippou::graph_board),
    ("POST", "/api/graph/history", Nippou::graph_history),
    ("POST", "/api/graph/csv", Nippou::graph_csv),
    ("GET", "/api/graph/review", |me, req| {
        let mut body = me.review_state(req)?.json();
        body["notice"] = me.notice(req)?;
        Ok(say(200, &body))
    }),
    ("POST", "/api/graph/review/notice/ack", Nippou::notice_ack),
    ("GET", "/graph/review", Nippou::review_page),
    ("GET", "/api/graph/review/closing", |me, req| {
        let (date, shift) = me.closing_target(req)?;
        Ok(say(200, &me.closing(req, &date, &shift, req.arg("pushed") == "1", false)?))
    }),
    ("POST", "/api/graph/review/ack", Nippou::review_ack),
];

/// 確かめを済ませた直(作業日・直・段)
#[derive(Default)]
pub(super) struct Reviewed(Mutex<HashSet<[String; 3]>>);

impl Reviewed {
    fn mark(&self, date: &str, shift: &str, stage: &str) {
        held(&self.0).insert([date, shift, stage].map(String::from));
        log::info("nippou.shift_review", &format!("直の確認を済ませました: {date} {shift} ({stage})"));
    }
    fn has(&self, date: &str, shift: &str, stage: &str) -> bool {
        held(&self.0).contains(&[date, shift, stage].map(String::from))
    }
}

/// 直の終わりの確かめの様子
struct Review {
    due: bool,
    date: String,
    shift: String,
    left: i64,
    reason: String,
    acknowledged: bool,
    stage: &'static str,
}

impl Review {
    fn new(date: &str, shift: &str, stage: &'static str) -> Self {
        Self { due: false, date: date.into(), shift: shift.into(), left: -1, reason: String::new(), acknowledged: false, stage }
    }
    fn json(&self) -> J {
        json!({"due": self.due, "report_date": self.date, "shift": self.shift, "minutes_left": self.left, "reason": self.reason, "acknowledged": self.acknowledged, "stage": self.stage})
    }
    fn notice(&self, level: &str) -> J {
        json!({"stage": self.stage, "report_date": self.date, "shift": self.shift, "text": self.reason, "level": level, "minutes_left": self.left})
    }
}

/// 時計の直
struct Clocked {
    date: String,
    shift: String,
    left: i64,
}

/// 期間の集計CSV を書いた結果
#[derive(Default)]
struct Written {
    days: Vec<(String, J)>,
    failed: Vec<(String, String)>,
}

/// 年月のフォルダの説明を置き直した結果
#[derive(Default)]
struct Sweep {
    checked: usize,
    again: Vec<String>,
    failed: Vec<(String, String)>,
}

impl Sweep {
    fn message(&self) -> String {
        let (names, n) = (format!("{LEGEND}・{GUIDE}"), self.again.len());
        if !self.failed.is_empty() {
            format!("{names} を {n}本 置き直しました(書けなかった年月のフォルダが {}か所)", self.failed.len())
        } else if n > 0 {
            format!("年月のフォルダの {names} が欠けていたので {n}本 置き直しました")
        } else {
            String::new()
        }
    }
}

/// `2026.08` と `26` の形か
fn month_of(day: &Path) -> Option<(u32, u32)> {
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    let folder = file_name(day.parent()?);
    let (year, month) = folder.split_once('.')?;
    (digits(year) && digits(month) && digits(&file_name(day)) && year.len() == 4).then(|| Some((year.parse().ok()?, month.parse().ok()?)))?
}

/// `<ライン>/<種類>/<年.月>/<日>` のうち、CSV のある日の、年月のフォルダ
fn month_folders(base: &Path) -> Vec<(PathBuf, u32, u32)> {
    let inside = |dir: &PathBuf| -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        all.sort();
        all
    };
    let mut level = vec![base.to_path_buf()];
    for _ in 0..4 {
        level = level.iter().flat_map(inside).filter(|p| p.is_dir()).collect();
    }
    let mut out: Vec<(PathBuf, u32, u32)> = Vec::new();
    for day in level {
        let (Some((year, month)), Some(folder)) = (month_of(&day), day.parent()) else { continue };
        if !out.iter().any(|(f, ..)| f == folder) && inside(&day).iter().any(|p| p.extension().is_some_and(|e| e == "csv")) {
            out.push((folder.into(), year, month));
        }
    }
    out
}

fn pick(board: &J, keys: &[&str]) -> Vec<J> {
    let tiles = board["tiles"].as_array();
    keys.iter().filter_map(|k| tiles?.iter().find(|t| t["key"] == *k).cloned()).collect()
}

impl Nippou {
    // ---------------------------------------------------------------- グラフ
    /// 目標。読めなければ無し
    fn target_of(&self, line: &str) -> J {
        json!(self.desk.masters.targets(&self.conf, &self.copier).of(line))
    }

    /// `more` は `parts` `mode` `target`
    fn graph_view(&self, req: &Req, line: &str, local: bool, (start, end): (NaiveDate, NaiveDate), report_date: &str, more: J) -> Result<J, Lost> {
        if local {
            self.desk.fill_missing(start, end, Some(line))?;
            if let Some(day) = day_of(report_date) {
                self.desk.fill_missing(day, day, Some(line))?;
            }
        }
        let mut given = self.place(line, local);
        (given["start"], given["end"], given["report_date"]) = (start.to_string().into(), end.to_string().into(), report_date.into());
        for (k, v) in more.as_object().into_iter().flatten() {
            given[k] = v.clone();
        }
        self.seen(view::graph, &mut given, req.now)
    }

    fn graph_page(&self, req: &Req) -> Out {
        let (line, end) = (self.own_line(), self.business_day(req)?);
        let (days, date) = ((month_start(end), end), date_text(end));
        let ask = json!({"parts": ["dashboard"], "mode": "day", "target": self.target_of(&line)});
        let first = match self.graph_view(req, &line, self.reads_local(&line), days, &date, ask.clone()) {
            Err(Lost::Backup(_)) => self.graph_view(req, &line, true, days, &date, ask),
            other => other,
        };
        match first {
            Err(lost) => lost.answer(),
            Ok(v) => self.page(req, "graph.html", "graph", self.ribbon(req)?, json!({"dashboard": v["dashboard"], "line_pick": self.line_pick(), "out_dir": self.out_dir()})),
        }
    }

    fn graph_board(&self, req: &Req) -> Out {
        let body = req.body();
        let days = match span(&body) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let (date, line) = (date_text(self.business_day(req)?), self.line_asked(&body));
        let mode = if body.get("mode").is_some_and(|m| m == "period") { "period" } else { "day" };
        button("graph_dashboard", &line, &format!("{}~{} {mode}", days.0, days.1));
        let target = if body.get("with_target").is_none_or(truthy) { self.target_of(&line) } else { J::Null };
        self.graph_view(req, &line, self.reads_local(&line), days, &date, json!({"parts": ["dashboard"], "mode": mode, "target": target})).map_or_else(Lost::answer, |v| Ok(say(200, &v["dashboard"])))
    }

    fn graph_history(&self, req: &Req) -> Out {
        let body = req.body();
        let days = match span(&body) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let line = self.line_asked(&body);
        button("graph_history", &line, &format!("{}~{}", days.0, days.1));
        self.graph_view(req, &line, self.reads_local(&line), days, "", json!({"parts": ["history"], "target": self.target_of(&line)})).map_or_else(Lost::answer, |v| Ok(say(200, &v["history"])))
    }

    // ---------------------------------------------------------------- 集計CSV
    fn graph_csv(&self, req: &Req) -> Out {
        let body = req.body();
        // Python と同じく、`null` も字にする(日付としては誤り)
        let raw = |name: &str| body.get(name).map_or_else(String::new, |v| strip(&py_str(v)).to_string());
        let today = Some(raw("report_date")).filter(|t| !t.is_empty()).map_or_else(|| Ok(date_text(self.business_day(req)?)), Ok::<_, String>)?;
        let (from, to) = (raw("start"), raw("end"));
        // `named` の日は、日報が無くても書く
        let (start, end, named) = if !from.is_empty() && !to.is_empty() {
            let (Some(start), Some(end)) = (iso_date(&from), iso_date(&to)) else { return Ok(bad_date()) };
            (start, end, if start == end { date_text(start) } else { String::new() })
        } else {
            let one = day_of(&today).unwrap_or(req.now.date());
            (one, one, today)
        };
        if let Err(no) = checked_span(start, end) {
            return Ok(no);
        }
        let line = self.line_asked(&body);
        let written = match self.write_period(&line, start, end, &named) {
            Err(Lost::Failed(why)) => return Ok(cannot_write(GRAPH, "集計CSVの書き出しに失敗しました", &why)),
            Err(lost) => return lost.answer(),
            Ok(w) => w,
        };
        let swept = self.sweep_legends();
        let period = if start == end { start.to_string() } else { format!("{start}〜{end}") };
        button("graph_csv", &line, &period);
        let mut out = csv_body(&written);
        for (k, v) in [
            ("period", json!(period)), ("start", json!(start.to_string())), ("end", json!(end.to_string())), ("line", json!(line)), ("message", json!(self.csv_message(&written, &period, &line, &swept))),
            ("legend_sweep", json!({"checked": swept.checked, "reissued": swept.again, "failed": swept.failed, "message": swept.message()})),
        ] {
            out[k] = v;
        }
        Ok(say(200, &out))
    }

    fn write_period(&self, line: &str, start: NaiveDate, end: NaiveDate, named: &str) -> Result<Written, Lost> {
        let (local, base) = (self.reads_local(line), self.conf.report_dir());
        let mut given = self.place(line, local);
        let (from, to) = (from_chrono(start), from_chrono(end));
        let found = if local {
            self.desk.fill_missing(start, end, Some(line))?;
            self.desk.store()?.kept_between(from, to, line)?
        } else {
            match view::any_there(&given["places"]) {
                Ok(true) => {}
                Ok(false) => return Err(self.backup_lost(line, None)),
                Err(why) => return Err(self.backup_lost(line, Some(&why))),
            }
            given["fill"] = self.desk.fill_rules();
            match Reading::open(&given, line).map_err(|why| self.backup_lost(line, Some(&why)))?.shifts(from, to) {
                Ok(found) => found,
                Err(Stop::Failed(why)) => return Err(Lost::Failed(why)),
                Err(_) => return Err(self.backup_lost(line, None)),
            }
        };
        let mut days: Vec<String> = Vec::new();
        for date in found.into_iter().map(|k| k.sum.report_date).chain(Some(named.to_string())).filter(|d| !d.is_empty()) {
            if !days.contains(&date) {
                days.push(date);
            }
        }
        days.sort_by_key(|d| (day_of(d).unwrap_or(start), d.clone()));
        let mut out = Written::default();
        for date in days {
            let got = if local {
                self.desk.put_day(&date, line, &base)
            } else {
                (given["date"], given["base"]) = (date.as_str().into(), base.display().to_string().into());
                daily::answer(&given).and_then(|got| got["failed"].as_str().map_or(Ok(()), |e| Err(e.to_string())).map(|()| got))
            };
            match got {
                Ok(got) => out.days.push((date, got)),
                Err(why) => out.failed.push((date, why)),
            }
        }
        Ok(out)
    }

    fn csv_message(&self, w: &Written, period: &str, line: &str, swept: &Sweep) -> String {
        let mut out = match &w.days[..] {
            [] => {
                let name = label(line, "");
                format!("{period} の {name} には出せるものがありませんでした(その期間に {name} で保存された日報がありません。別のラインで取り込んだぶんは、この端末のラインを変えてから出してください)")
            }
            [(_, one)] => {
                let n = |kind: &str| one["files"][kind][1].to_string();
                let mut out = format!("{} に3本出しました\n直ごとの集計 {}件 / 明細 {}行 / 停止内訳 {}行", text(one, "folder"), n("aggregate"), n("detail"), n("stop"));
                let placed: Vec<String> = super::paths(&one["placed"]).iter().map(|p| file_name(p)).collect();
                if !placed.is_empty() {
                    out += &format!("\n年月のフォルダに {} を置きました", placed.join("・"));
                }
                out
            }
            many => format!("{period} の {}日ぶん {}本を出しました\n{} の{line}/集計/年月/日 のフォルダに入っています", many.len(), many.len() * 3, self.conf.report_dir().display()),
        };
        if !w.failed.is_empty() {
            out += &format!("\n出せなかった日が {}日あります", w.failed.len());
        }
        let again = swept.message();
        if again.is_empty() { out } else { format!("{out}\n{again}") }
    }

    /// 前に書いた年月のフォルダの説明を、いまの版にそろえる
    fn sweep_legends(&self) -> Sweep {
        let mut out = Sweep::default();
        for base in self.conf.summary_dirs() {
            for (folder, year, month) in month_folders(&base) {
                out.checked += 1;
                match daily::place(Date { year, month, day: 1 }, &folder.join(LEGEND), &folder.join(GUIDE)) {
                    Ok(placed) => out.again.extend(placed),
                    Err(why) => out.failed.push((folder.display().to_string(), why)),
                }
            }
        }
        if !out.again.is_empty() {
            log::info(GRAPH, &format!("CSVの読み方を {} か所に出し直しました", out.again.len()));
        }
        for (folder, why) in &out.failed {
            log::warn(GRAPH, &format!("CSVの読み方を出し直せませんでした: {folder} ({why})"));
        }
        out
    }

    // ---------------------------------------------------------------- 直の終わりの確かめ
    fn clocked(&self, req: &Req) -> Done<Clocked> {
        let work = held(&self.work);
        let (clock, day) = (work.clock(&req.store()?.shift_rows()?), work.day_shift());
        Ok(Clocked { date: date_text(clock.today(req.now, day)), shift: clock.now(req.now, day), left: clock.minutes_left(req.now, day) })
    }
    fn recalling(&self) -> bool {
        held(&self.work).recall.active
    }

    /// 残り5分の自動確定が、共有へ送れたか。`(段, 文)`。自動で送っていなければ `None`
    fn auto_outcome(&self, req: &Req, c: &Clocked) -> Done<Option<(&'static str, String)>> {
        let (store, key) = (req.store()?, (c.date.clone(), self.own_line(), c.shift.clone()));
        let rows = store.pressed(&key)?;
        let Some(last) = rows.iter().rfind(|p| ["送れた", "一部送れなかった", "送れなかった", "関門で止めた", "送るもの無し"].contains(&p.result.as_str())).filter(|p| p.via == VIA_AUTO_CLOSE) else { return Ok(None) };
        let pending = store.unsent_shifts()?.contains(&key);
        Ok(match (last.result.as_str(), pending) {
            ("送れた", false) => Some((AUTO, format!("残り5分の自動確定で、{} を共有へ自動で保存しました。実績を確かめてください", c.shift))),
            ("送れた", true) | (_, false) => None,
            ("関門で止めた", _) => Some((AUTO_FAIL, "自動では共有へ送れませんでした。直すところがあります(入力画面の帯を見て直し、「共有へ保存」を押してください)".into())),
            _ => Some((AUTO_FAIL, "自動では共有へ送れませんでした。共有に届きません(つながったら「共有へ保存」を押してください)".into())),
        })
    }

    /// 終わったのに共有へ渡していない直(名前の順のはじめ)
    fn ended_unsent(&self, req: &Req, c: &Clocked) -> Done<Option<(String, String)>> {
        let line = self.own_line();
        let all: BTreeSet<(String, String)> = req.store()?.unsent_shifts()?.into_iter().filter(|k| k.1 == line).map(|k| (k.0, k.2)).filter(|k| *k != (c.date.clone(), c.shift.clone())).collect();
        Ok(all.into_iter().next())
    }

    fn review_state(&self, req: &Req) -> Done<Review> {
        let (c, recall) = (self.clocked(req)?, self.recalling());
        if let Some((AUTO, reason)) = self.auto_outcome(req, &c)?.filter(|_| !recall) {
            if !self.reviewed.has(&c.date, &c.shift, AUTO) {
                return Ok(Review { due: true, reason, ..Review::new(&c.date, &c.shift, AUTO) });
            }
        }
        if let Some((date, shift)) = self.ended_unsent(req, &c)?.filter(|_| !recall) {
            if !self.reviewed.has(&date, &shift, END) {
                let reason = format!("{date} {shift} は終わりましたが、まだ共有へ渡していません。ここで済ませてください");
                return Ok(Review { due: true, reason, ..Review::new(&date, &shift, END) });
            }
        }
        Ok(Review { left: c.left, acknowledged: self.reviewed.has(&c.date, &c.shift, WARN), ..Review::new(&c.date, &c.shift, WARN) })
    }

    /// 帯に出す知らせ
    fn notice(&self, req: &Req) -> Done<J> {
        let (c, recall) = (self.clocked(req)?, self.recalling());
        if recall {
            return Ok(J::Null);
        }
        if let Some((AUTO_FAIL, reason)) = self.auto_outcome(req, &c)? {
            let seen = self.reviewed.has(&c.date, &c.shift, AUTO_FAIL);
            return Ok(if seen { J::Null } else { Review { reason, ..Review::new(&c.date, &c.shift, AUTO_FAIL) }.notice("error") });
        }
        let key = (c.date.clone(), self.own_line(), c.shift.clone());
        let saved = !req.store()?.page_numbers(&key)?.is_empty();
        let pushed = self.desk.push_mark(&key)?["state"] == "saved";
        if self.reviewed.has(&c.date, &c.shift, WARN) || !saved || pushed || !(0..=WARN_MINUTES).contains(&c.left) {
            return Ok(J::Null);
        }
        let when = if c.left == 0 { "直の終わりです".to_string() } else { format!("あと{}分で直の終わりです", c.left) };
        Ok(Review { left: c.left, reason: format!("{when}。打ち終えたら「共有へ保存」を押してください"), ..Review::new(&c.date, &c.shift, WARN) }.notice(WARN))
    }

    fn notice_ack(&self, req: &Req) -> Out {
        let body = req.body();
        let (stage, date, shift) = (sent(&body, "stage"), sent(&body, "report_date"), sent(&body, "shift"));
        if ![WARN, AUTO_FAIL].contains(&stage.as_str()) || date.is_empty() || shift.is_empty() {
            return Ok(refuse(400, "bad_request", "どの知らせかが分かりません"));
        }
        self.reviewed.mark(&date, &shift, &stage);
        button("shift_notice_ack", &self.own_line(), &format!("{date}/{shift}/{stage}"));
        Ok(say(200, &json!({"acknowledged": true, "stage": stage})))
    }

    // ---------------------------------------------------------------- 締めくくり
    /// 締めくくる直
    fn closing_target(&self, req: &Req) -> Done<(String, String)> {
        let state = self.review_state(req)?;
        if state.due {
            return Ok((state.date, state.shift));
        }
        let c = self.clocked(req)?;
        let key: Key = (c.date.clone(), self.own_line(), c.shift.clone());
        if req.store()?.page_numbers(&key)?.is_empty() {
            if let Some(ended) = self.ended_unsent(req, &c)? {
                return Ok(ended);
            }
        }
        Ok((c.date, c.shift))
    }

    fn closing(&self, req: &Req, date: &str, shift: &str, just_pushed: bool, after_push: bool) -> Done<J> {
        let (store, key) = (req.store()?, (date.to_string(), self.own_line(), shift.to_string()));
        let pages = store.page_numbers(&key)?.len();
        let report = checks::run(store, &Ask { key: key.clone(), codes: self.desk.stop_codes(), admin: self.editor(), skip: after_push, screen: None })
            .inspect_err(|e| log::error(GRAPH, &format!("締めくくりのチェックでエラー {date}/{shift}\n{e}")));
        let counted = report.is_ok();
        let findings: Vec<J> = report.map(|r| r.findings.iter().map(|f| f.json()).collect()).unwrap_or_default();
        let unsynced = store.unsent_pages()?.iter().filter(|k| (&k.0, &k.1, &k.2) == (&key.0, &key.1, &key.2)).count();
        let (shown, current) = (date_text(self.business_day(req)?), self.current(req)?.key == key);
        let who = if !date.is_empty() && date != shown { format!("{date} {shift}") } else { shift.to_string() };
        let action = match (pages, findings.len(), unsynced) {
            (0, ..) => "none",
            (_, 1.., _) => "fix",
            (_, _, 1..) => "push",
            _ => "done",
        };
        let (name, level, note) = match action {
            "none" => ("確認しました", "ok", ""),
            "fix" => ("直しに戻る", "error", "直すところを直してから、もう一度ここへ戻ってきてください"),
            "push" if current => ("共有へ保存して終わる", "todo", "押すと、この直を共有の日報管理へ書き写します(共有へ出ていない前の直は、入力画面の赤い帯から)"),
            "push" => ("過去分を共有へ送って終わる", "todo", "押すと、共有へ出ていない過去分(前の直)ぜんぶを古い順に共有の日報管理へ書き写します(いまの直の途中には引っかかりません)"),
            _ if after_push => ("確認しました", "ok", "この直は共有へ保存済みです。「確認しました」で入力画面へ戻ります(直したら、もう一度「共有へ保存」を押してください)"),
            _ => ("確認しました(終わる)", "ok", "この直でやることは残っていません"),
        };
        let headline = match action {
            "none" => format!("{who} は、まだ1ページも保存されていません"),
            "fix" => format!("{who} に直すところが{}件 あります ── このままでは共有へ保存できません", findings.len()),
            "push" => format!("{who} の{pages}ページを、まだ共有へ渡していません{}", if counted { "" } else { "(確かめられませんでした)" }),
            _ if just_pushed => format!("{who} を共有へ渡しました({pages}ページ)"),
            _ => format!("{who} は共有へ渡してあります({pages}ページ)"),
        };
        Ok(json!({"report_date": date, "line": key.1, "shift": shift, "pages": pages, "unsynced": unsynced, "findings": findings, "counted": counted, "just_pushed": just_pushed, "action": action, "label": name, "level": level,
            "headline": headline, "note": note, "shown_date": shown, "who": who, "can_push": action == "push", "current": current, "push_scope": if current { "current" } else { "previous" }, "after_push": after_push}))
    }

    fn review_page(&self, req: &Req) -> Out {
        let (line, end) = (self.own_line(), self.business_day(req)?);
        let report_date = date_text(end);
        let after = Some((strip(req.arg("report_date")).to_string(), strip(req.arg("shift")).to_string())).filter(|(d, s)| req.arg("after") == "push" && !d.is_empty() && !s.is_empty());
        let pushed = after.is_some();
        let (date, shift) = after.map_or_else(|| self.closing_target(req), Ok)?;
        let closing = self.closing(req, &date, &shift, pushed, pushed)?;
        let ask = json!({"parts": ["dashboard", "today", "history"], "mode": "day", "target": self.target_of(&line)});
        let v = match self.graph_view(req, &line, true, (month_start(end), end), &report_date, ask) {
            Ok(v) => v,
            Err(lost) => return lost.answer(),
        };
        let cue = if playable(&self.conf).contains(&DAILY_RESULT) && self.cues.take(&format!("{DAILY_RESULT}:{date}:{shift}")) { DAILY_RESULT } else { "" };
        let reason = if pushed { format!("共有へ保存しました。{} の実績です ── 確かめたら「{}」を押してください", text(&closing, "who"), text(&closing, "label")) } else { String::new() };
        self.page(req, "graph_review.html", "graph", self.ribbon(req)?, json!({
            "sound_cue": cue, "today": v["today"], "figures": pick(&v["dashboard"], &FIGURES), "stop_tiles": pick(&v["dashboard"], &STOPS), "history": v["history"], "report_date": report_date, "line": line,
            "closing": closing, "after_push": pushed, "target_date": date, "target_shift": shift, "after_reason": reason}))
    }

    fn review_ack(&self, req: &Req) -> Out {
        let (body, line) = (req.body(), self.own_line());
        let done = |more: &[(&str, J)], shift: &str, stage: &str| {
            let mut out = Map::from_iter([("acknowledged".to_string(), json!(true)), ("stage".into(), stage.into()), ("message".into(), format!("{shift} の実績を確認しました").into()), ("next".into(), "/".into())]);
            out.extend(more.iter().map(|(k, v)| (k.to_string(), v.clone())));
            say(200, &J::Object(out))
        };
        if body.get("after").is_some_and(|a| a == "push") {
            let (date, shift, state) = (sent(&body, "report_date"), sent(&body, "shift"), self.review_state(req)?);
            let mut stage = "";
            if state.due && (&state.date, &state.shift) == (&date, &shift) {
                stage = state.stage;
                self.reviewed.mark(&date, &shift, stage);
            }
            button("shift_review_ack", &line, &format!("{date}/{shift}/after_push{}{stage}", if stage.is_empty() { "" } else { "/" }));
            return Ok(done(&[("after", "push".into())], &shift, stage));
        }
        let asked = sent(&body, "stage");
        let stage = [WARN, END, AUTO].into_iter().find(|s| *s == asked).unwrap_or(WARN);
        let (date, shift) = self.closing_target(req)?;
        self.reviewed.mark(&date, &shift, stage);
        button("shift_review_ack", &line, &format!("{date}/{shift}/{stage}"));
        Ok(done(&[], &shift, stage))
    }
}

/// 書いた日ごとの答え
fn csv_body(w: &Written) -> J {
    let counts = |one: &J| -> Map<String, J> { one["files"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v[1].clone())).collect() };
    let placed = |one: &J| one["placed"].as_array().is_some_and(|p| !p.is_empty());
    let days: Vec<J> = w.days.iter().map(|(date, one)| json!({"report_date": date, "dir": one["folder"], "counts": counts(one), "legend_reissued": placed(one)})).collect();
    let first = w.days.first().map(|(_, one)| one);
    let of = |name: &str| first.map_or("", |one| text(one, name));
    let mut out = json!({"day_count": days.len(), "file_count": days.len() * 3, "days": days, "failed": w.failed, "dir": of("folder"), "legend_path": of("legend"), "guide_path": of("guide"), "legend_reissued": w.days.iter().any(|(_, one)| placed(one))});
    if let [(_, one)] = &w.days[..] {
        for (kind, v) in one["files"].as_object().into_iter().flatten() {
            let head = if kind == "aggregate" { String::new() } else { format!("{kind}_") };
            (out[format!("{head}path")], out[format!("{head}count")]) = (v[0].clone(), v[1].clone());
        }
    }
    out
}
