//! 入力画面のまわりに出すこと(元: `logic/` の shift_anchor・shift_boundary・prev_shift・sheet_strip・push_mark・backfill・entry_findings・handover と、`services/`・`presenters/flow` の対応する所)
//!
//! 知らせの文は、どれも Python と同じ

use std::collections::BTreeMap;

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{json, Value as J};

use super::checks::{self, Ask, Report};
use super::clock::{back, date_text, minutes_between, Clock};
use crate::line_names;
use crate::log;
use crate::nippou::lots::day_of;
use crate::nippou::shift::{chosen, parse_hhmm, ShiftRow};
use crate::nippou::store::{Done, Key, Store};
use crate::pyjson::dumps_indent;
use crate::pynum::{is_space, strip};
use crate::pytime::iso_datetime;

pub const PUSH_LABEL: &str = "過去分を共有へ送る";

/// 「8月1日」
pub fn short_date(date: &str) -> String {
    let Some((head, rest)) = date.split_once('月') else { return String::new() };
    let month: String = head.chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    let day: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if month.is_empty() || day.is_empty() || !rest[day.len()..].starts_with('日') { String::new() } else { format!("{month}月{day}日") }
}

pub fn about(date: &str, shift: &str) -> String {
    [short_date(date), strip(shift).to_string()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

// -------------------------------------------------------------- 直の固定
#[derive(Clone, Default)]
pub struct Anchor {
    pub active: bool,
    pub date: String,
    pub line: String,
    pub shift: String,
    pub started_at: String,
}

impl Anchor {
    pub fn filled(&self) -> bool {
        self.active && !self.date.is_empty() && !self.shift.is_empty()
    }
    pub fn start(date: &str, line: &str, shift: &str, now: NaiveDateTime) -> Self {
        Self { active: true, date: date.into(), line: line.into(), shift: shift.into(), started_at: crate::nippou::hand::iso(now) }
    }
    pub fn read(v: &J) -> Self {
        let t = |name| crate::nippou::text(v, name).to_string();
        Self { active: v["active"] == true, date: t("report_date"), line: t("line"), shift: t("shift"), started_at: t("started_at") }
    }
    pub fn json(&self) -> J {
        json!({"active": self.active, "report_date": self.date, "line": self.line, "shift": self.shift, "started_at": self.started_at})
    }
}

/// 固定した直を、まだ打てるか
#[derive(Default)]
pub struct Standing {
    pub open: bool,
    pub expired: bool,
    left: i64,
    over: i64,
    pub message: String,
}

impl Standing {
    pub fn json(&self) -> J {
        json!({"open": self.open, "expired": self.expired, "minutes_left": self.left, "minutes_over": self.over, "message": self.message})
    }

    pub fn of(anchor: &Anchor, clock: &Clock, now: NaiveDateTime, grace: i64) -> Self {
        if !anchor.filled() {
            return Self::default();
        }
        let day = day_of(&anchor.date);
        let Some(end) = day.and_then(|d| clock.end_at(&anchor.shift, d)) else { return Self { open: true, ..Self::default() } };
        let close = day.and_then(|d| clock.input_close_at(&anchor.shift, d)).filter(|c| *c > end);
        let over = minutes_between(end, now);
        let until = |when: NaiveDateTime| -minutes_between(when, now);
        let soon = |left: i64| Self {
            open: true, expired: false, left, over,
            message: format!("{}の時間は{over}分前に終わっています。あと{left}分で見るだけになります ── 打ち終えたら「保存(確定)」と「共有へ保存」まで済ませてください。", anchor.shift),
        };
        let ended = || Self {
            expired: true, over,
            message: format!("{}({})は終わっています。この画面は見るだけです ── 打つことも保存することもできません。\n次の直を始めるときは「作業者を選ぶ」を押してください。終わった直を直すときは「記録を見る」から呼び出します(管理者モードが要ります)。", anchor.shift, anchor.date),
            ..Self::default()
        };
        if over < 0 {
            return Self { open: true, left: grace + until(close.unwrap_or(end)), ..Self::default() };
        }
        let passed = match close {
            Some(close) if until(close) > 0 => {
                let left = until(close) + grace;
                let message = format!("{}の定時({})を過ぎています。残業の行は{}まで打てます(あと{left}分で見るだけになります) ── 打ち終えたら「保存(確定)」と「共有へ保存」まで済ませてください。",
                                      anchor.shift, end.format("%H:%M"), close.format("%H:%M"));
                return Self { open: true, left, over, message, expired: false };
            }
            Some(close) => minutes_between(close, now),
            None => over,
        };
        if grace > passed { soon(grace - passed) } else { ended() }
    }
}

// -------------------------------------------------------------- 直をまたいだ
#[derive(Clone, Default, PartialEq)]
pub struct Spot {
    pub date: String,
    pub shift: String,
    pub page: i64,
}

impl Spot {
    pub fn new(date: &str, shift: &str, page: i64) -> Self {
        Self { date: date.into(), shift: shift.into(), page }
    }
    pub fn filled(&self) -> bool {
        !self.date.is_empty() && !self.shift.is_empty()
    }
    pub fn same_shift(&self, date: &str, shift: &str) -> bool {
        self.date == date && self.shift == shift
    }
    pub fn label(&self) -> String {
        strip(&format!("{} {}", self.date, self.shift)).into()
    }
    pub fn json(&self) -> J {
        json!({"report_date": self.date, "shift": self.shift, "page": self.page})
    }
}

/// 開いた直と、いまの直。違っていれば、どちらに入れるかを聞く
pub struct Crossing {
    pub crossed: bool,
    pub opened: Spot,
    pub current: Spot,
}

impl Crossing {
    pub fn check(opened: Spot, current: Spot) -> Self {
        Self { crossed: opened.filled() && current.filled() && !opened.same_shift(&current.date, &current.shift), opened, current }
    }
    pub fn message(&self) -> String {
        if !self.crossed {
            return String::new();
        }
        let head = match self.kind() {
            "both" => "報告日と直が変わりました",
            "date" => "報告日が変わりました",
            _ => "直が変わりました",
        };
        format!("{head}。この画面は {} として開いていますが、いまは {} です。どちらに入れるか選んでください。", self.opened.label(), self.current.label())
    }
    fn kind(&self) -> &'static str {
        match (self.opened.date != self.current.date, self.opened.shift != self.current.shift) {
            _ if !self.crossed => "",
            (true, true) => "both",
            (true, false) => "date",
            _ => "shift",
        }
    }
    pub fn chosen(&self, choice: &str) -> Option<&Spot> {
        match choice {
            "opened" => Some(&self.opened),
            "current" => Some(&self.current),
            _ => None,
        }
    }
    pub fn json(&self) -> J {
        let (o, c) = (&self.opened, &self.current);
        let choices = if self.crossed {
            json!([{"value": "opened", "label": format!("{} に入れる", o.label()), "note": format!("さっきまで打っていたページの続きとして、ページ{} へ保存します。直の終わりに打ち終えたぶんはこちらです。", o.page)},
                   {"value": "current", "label": format!("{} に入れる", c.label()), "note": format!("直が替わったので、{} のページ{} として保存します。", c.label(), c.page)}])
        } else {
            json!([])
        };
        json!({"crossed": self.crossed, "kind": self.kind(), "opened": o.json(), "current": c.json(), "message": self.message(), "choices": choices})
    }
}

// -------------------------------------------------------------- 前の直
/// 前の直(直の名前・その日)
pub fn previous_of(shift: &str, day: NaiveDate) -> Option<(&'static str, NaiveDate)> {
    Some(match shift {
        "1直" | "日勤" => ("3直", back(day, 1)),
        "2直" => ("1直", day),
        "3直" => ("2直", day),
        "4直" => ("5直", back(day, 1)),
        "5直" => ("4直", day),
        _ => return None,
    })
}

fn is_base(shift: &str) -> bool {
    ["1直", "2直", "3直", "日勤"].contains(&shift)
}

/// 前の直に日報が無いときの知らせ。`saved` は、そのラインの新しい順の(報告日・直)
pub fn previous_notice(line: &str, shift: &str, day: NaiveDate, saved: &[(String, String)], has: impl Fn(&Key) -> Done<bool>, quiet: bool) -> Done<J> {
    let blank = json!({"warn": false, "report_date": "", "shift": "", "line": line, "message": "", "reason": ""});
    let Some((name, before)) = previous_of(shift, day) else { return Ok(blank) };
    let date = date_text(before);
    let base = json!({"warn": false, "report_date": date, "shift": name, "line": line, "message": "", "reason": ""});
    let since = back(day, 14);
    let seen = saved.iter().any(|(d, s)| s == name && day_of(d).is_some_and(|d| d >= since));
    if quiet || !seen || has(&(date.clone(), line.into(), name.into()))? || saved.iter().any(|(d, s)| *d == date && is_base(s) != is_base(name)) {
        return Ok(base);
    }
    Ok(json!({"warn": true, "report_date": date, "shift": name, "line": line, "message": format!("前の直({date} {name} / {})に、保存された日報が1ページもありません。", line_names::label(line, "")),
        "reason": "打っていない直だったのなら、そのままで結構です。入れ忘れ・保存し忘れなら、後から作れます ── 「記録を見る」の「日付を指定して見る」でその直を選び、「この直を後から作る」を押してください(管理者モード)。「後日作成」の印が残ります。"}))
}

// -------------------------------------------------------------- その日の紙の束
/// `saved` は(報告日・直・ページ・共有へ出たか)。新しい順
pub fn sheets(saved: &[(String, String, i64, bool)], date: &str, line: &str, shift: &str, page: i64) -> J {
    let order = |s: &str| ["1直", "2直", "3直", "日勤"].iter().position(|n| *n == s).unwrap_or(4);
    let short = short_date(date);
    // (共有へ出たか・保存したか)
    let mut found: BTreeMap<(usize, String, i64), (bool, bool)> = saved.iter().filter(|(d, s, p, _)| d == date && !s.is_empty() && *p >= 1)
        .map(|(_, s, p, synced)| ((order(s), s.clone(), *p), (*synced, true))).collect();
    if !shift.is_empty() && page >= 1 {
        found.entry((order(shift), shift.into(), page)).or_insert((false, false));
    }
    let is_now = |s: &str, p: i64| !shift.is_empty() && s == shift && p == page;
    let list: Vec<J> = found.iter().map(|((_, s, p), (synced, kept))| {
        let now = is_now(s, *p);
        let label = format!("{}{s} {p}ページ目", if short.is_empty() { String::new() } else { format!("{short} ") });
        let (state, mark) = if !kept { ("new", "発行したて") } else if *synced { ("synced", "共有済") } else { ("pending", "未送信") };
        let open_as = if now { "" } else if !shift.is_empty() && s == shift { "page" } else { "paper" };
        let note = match (now, *kept) {
            (true, false) => format!("{label} ── いま開いているページです(まだ保存していません)"),
            (true, true) => format!("{label} ── いま開いているページです。{}", if *synced { "共有へ出ています" } else { "この端末にあります(共有へは未送信)" }),
            _ => format!("{label} ── {}。{}", if *synced { "共有へ出ています" } else { "共有へ未送信です" }, if open_as == "page" { "押すとこのページに切り替わります" } else { "押すと中身を読めます(直せません)" }),
        };
        json!({"shift": s, "page": p, "short_date": short, "now": now, "synced": synced, "saved": kept, "state": state, "mark": mark, "label": label, "open_as": open_as, "note": note})
    }).collect();
    let others: Vec<(&str, bool)> = found.iter().filter(|((_, s, p), _)| !is_now(s, *p)).map(|((_, s, _), (synced, kept))| (s.as_str(), *kept && !synced)).collect();
    let summary = if list.is_empty() {
        String::new()
    } else if others.is_empty() {
        "この日のページは、いま開いているこの1枚だけです".into()
    } else {
        let waiting = others.iter().filter(|o| o.1).count();
        format!("この日のページは{}枚あります{}{}", list.len(), if others.iter().any(|o| o.0 != shift) { "(別の直のぶんも残っています ── 押すと読めます)" } else { "(押すとそのページに切り替わります)" },
                if waiting > 0 { format!("。うち{waiting}枚は共有へ未送信です") } else { String::new() })
    };
    json!({"report_date": date, "line": line, "count": list.len(), "summary": summary, "sheets": list})
}

// -------------------------------------------------------------- 共有へ保存した印
/// 押した記録の1つ
pub struct Pressed {
    pub at: String,
    pub result: String,
    pub by: String,
    pub worker: String,
    pub via: String,
}

/// 今日なら時刻だけ、ほかの日なら「8/1 08:05」
fn moment(at: NaiveDateTime, now: NaiveDateTime) -> String {
    at.format(if at.date() == now.date() { "%H:%M" } else { "%-m/%-d %H:%M" }).to_string()
}

fn words(text: &str) -> String {
    text.split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn push_mark(pages: usize, unsent: usize, history: &[Pressed], now: NaiveDateTime) -> J {
    const AGAIN: &str = "もう一度「共有へ保存」を押してください";
    let auto = |p: &Pressed| words(&p.by) == "(自動確定)";
    let made = |state: &str, pressed: Option<&Pressed>, automatic: bool| {
        let at = pressed.and_then(|p| iso_datetime(&p.at)).map_or(String::new(), |t| moment(t, now));
        let by = pressed.filter(|p| !auto(p)).map_or(String::new(), |p| Some(words(&p.by)).filter(|t| !t.is_empty()).unwrap_or_else(|| words(&p.worker)));
        let when = [at.as_str(), by.as_str()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        let paren = if when.is_empty() { String::new() } else { format!("({when})") };
        let (level, text) = match state {
            "saved" => ("ok", format!("この直は{}共有へ保存済み{paren}", if automatic { "自動で" } else { "" })),
            "stale" => ("todo", format!("共有へ保存したあとに直した行があります。{AGAIN}")),
            "failed" => ("todo", format!("共有へ保存で送れなかったページがあります{paren}。{AGAIN}")),
            "unsent" => ("quiet", "この直はまだ共有へ保存していません".into()),
            _ => ("quiet", String::new()),
        };
        json!({"state": state, "shown": state != "none", "level": level, "text": text, "at": at, "by": by, "auto": automatic})
    };
    if pages == 0 {
        return made("none", None, false);
    }
    let last = history.iter().rev().find(|p| ["送れた", "送るもの無し"].contains(&p.result.as_str()));
    if unsent == 0 {
        return last.map_or_else(|| made("none", None, false), |p| made("saved", Some(p), auto(p)));
    }
    let latest = history.iter().rev().find(|p| ["送れた", "送るもの無し", "一部送れなかった", "送れなかった"].contains(&p.result.as_str()));
    match latest {
        Some(p) if p.result.contains("なかった") => made("failed", Some(p), false),
        _ => made(if last.is_some() { "stale" } else { "unsent" }, last, false),
    }
}

// -------------------------------------------------------------- 後日作成
pub fn backfill_text(opened: &str, terminal: &str, note: &str) -> String {
    let when: String = opened.chars().take(16).collect::<String>().replace('T', " ").replace('-', "/");
    let parts = [when.as_str(), terminal].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
    let text = if parts.is_empty() { "後日作成".to_string() } else { format!("後日作成({parts})") };
    if note.is_empty() { text } else { format!("{text} 理由: {note}") }
}

// -------------------------------------------------------------- この直の直すところ
pub fn standing_findings(report: Option<&Report>) -> J {
    let (date, line, shift) = report.map_or(("", "", ""), |r| (&r.key.0, &r.key.1, &r.key.2));
    let (at_end, now): (Vec<_>, Vec<_>) = report.iter().flat_map(|r| &r.findings).partition(|f| f.at_shift_end());
    let (n, e) = (now.len(), at_end.len());
    let (level, headline) = match (report.is_some(), n, e) {
        (false, ..) => ("", String::new()),
        (_, 0, 0) => ("ok", "いまの直に直すところはありません。このまま共有へ保存できます。".into()),
        (_, 0, _) => ("todo", format!("いまの直は、ここまで直すところはありません。直の終わりまでに埋めるものが {e}件 あります。")),
        _ => ("error", format!("いまの直に、直すところが {n}件 あります{} ── このままでは共有へ保存できません。", if e > 0 { format!("(ほかに、直の終わりまでに {e}件)") } else { String::new() })),
    };
    let list = |all: &[&checks::Finding]| all.iter().map(|f| f.json()).collect::<Vec<_>>();
    json!({"counted": report.is_some(), "level": level, "headline": headline, "any_left": n + e > 0, "about": if report.is_some() { about(date, shift) } else { String::new() }, "who": "いまの直",
        "report_date": date, "line": line, "shift": shift, "now": list(&now), "at_end": list(&at_end)})
}

// -------------------------------------------------------------- 前の直の始末
/// 共有へ出ていない直
pub struct Left {
    pub key: Key,
    pub pages: usize,
    pub problems: Vec<String>,
    pub taken_by: String,
    taken_at: String,
    failed: bool,
    workers: Vec<String>,
}

impl Left {
    pub fn name(&self) -> String {
        format!("{} {} {}", self.key.0, line_names::label(&self.key.1, ""), self.key.2)
    }
    fn who(&self) -> String {
        format!("作業者: {}", if self.workers.is_empty() { "(未記入)".into() } else { self.workers.join("・") })
    }
    pub fn note(&self) -> Option<String> {
        if self.taken_by.is_empty() {
            return None;
        }
        let when: String = self.taken_at.replace('T', " ").chars().take(16).collect();
        let head = format!("{} を {} が引き継ぎました({when})", self.name(), self.taken_by);
        Some(if self.problems.is_empty() { head } else { format!("{head}。直すところが {}件 残っています ── 管理者が直して共有へ出すまで消えません", self.problems.len()) })
    }
    fn json(&self) -> J {
        json!({"report_date": self.key.0, "line": self.key.1, "shift": self.key.2, "pages": self.pages, "problems": self.problems, "clean": self.problems.is_empty(), "taken": !self.taken_by.is_empty(),
            "taken_by": self.taken_by, "taken_at": self.taken_at, "key_text": self.name(), "push_failed": self.failed, "workers": self.workers, "who_text": self.who()})
    }
}

/// 送っていない直を集める。いまの直は入れない
pub fn left_behind(store: &Store, current: &Key, admin: bool, codes: &std::collections::BTreeSet<String>) -> Done<Vec<Left>> {
    let mut keys: Vec<Key> = Vec::new();
    for key in store.unsent_shifts()? {
        if key != *current && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.into_iter().map(|key| {
        let report = checks::run(store, &Ask { key: key.clone(), codes: codes.clone(), admin, skip: false, screen: None })?;
        let (taken_by, taken_at) = store.handover_of(&key)?.unwrap_or_default();
        let mut workers: Vec<String> = Vec::new();
        for text in store.page_workers(&key)? {
            for name in text.split(is_space).filter(|n| !n.is_empty()) {
                if !workers.iter().any(|w| w == name) {
                    workers.push(name.into());
                }
            }
        }
        let problems = report.findings.iter().map(|f| strip(&format!("{} {}", f.place(), f.message)).to_string()).collect();
        let failed = store.pressed(&key)?.iter().rfind(|p| ["送れた", "一部送れなかった", "送れなかった"].contains(&p.result.as_str())).is_some_and(|p| p.result != "送れた");
        Ok(Left { pages: report.pages, problems, taken_by, taken_at, failed, workers, key })
    }).collect()
}

const WHY_LINE: &str = "この帯は何を止めていて、2つのボタンは何をする?";
const WHY_MORE: &str = "前の直が共有の日報管理へ出るまで、この帯は出たままです。入力を止めるのは、いまの直にまだ1ページも保存が無いあいだだけ ── 1ページでも保存したあとは、どちらのボタンも押さずに続けられます(打ちかけを抱えた人を途中で止めないためです)。「過去分を共有へ送る」は、いまの直ではない未送信の直(溜まった過去分ぜんぶ)を古い順に1回で共有へ出します ── いまの直の途中(最終時間・休憩がまだ)には引っかかりません。押すことは直すことではないので誰でも押せます。送れた直はこれで消えます(エラーのある直は送らずにこの帯に残します。管理者が直せば同じボタンで送れます)。いまの直は、直の終わりにふだんの「共有へ保存」で送ります。「直せないまま引き継ぐ」は、直すところが残っているのを承知で先へ進むときに押します ── 誰が・いつ・何を残したまま引き継いだかを記録して、止まりを外します。片付けではないので、共有へ出るまでこの帯は消えません。";

/// 入力を始めてよいか
#[derive(Default)]
pub struct Gate {
    pub blocked: bool,
    pub left: Vec<Left>,
}

impl Gate {
    pub fn decide(left: Vec<Left>, started: bool, read_only: bool) -> Self {
        Self { blocked: left.iter().any(|l| l.taken_by.is_empty()) && !started && !read_only, left }
    }

    pub fn message(&self) -> String {
        let (left, n) = (&self.left, self.left.len());
        if left.is_empty() {
            return String::new();
        }
        let names = left.iter().map(|l| format!("{} {}", l.name(), l.who())).collect::<Vec<_>>().join("、");
        let mut lines = vec![if n > 1 { format!("前の直が共有へ出ていません({n}直ぶん): {names}") } else { format!("前の直({names})が共有へ出ていません") }];
        if self.blocked {
            lines.push("片付けるまで、この直の入力は始められません。".into());
        }
        let (count, clean) = (left.iter().map(|l| l.problems.len()).sum::<usize>(), left.iter().filter(|l| l.problems.is_empty()).count());
        if count == 0 {
            lines.push(format!("前の直に直すところはありません ── 「{PUSH_LABEL}」を押せば済みます(誰でも押せます。いまの直の途中には引っかかりません)。"));
            if left.iter().any(|l| l.failed) {
                lines.push(format!("ただし さっき共有へ送ろうとしたとき(共有へ保存・自動確定)は共有へ届きませんでした。届くまで待てないときは「直せないまま引き継ぐ」で入力を始められます(前の直は手元に残り、届くようになってから「{PUSH_LABEL}」で送ります ── いまの直を打ち始めたあとでも、いまの直の途中には引っかかりません)。"));
            }
            return lines.join("\n");
        }
        lines.push(format!("直すところが {count}件 残っています。前の直の間違いは、この画面からは直せません。"));
        if clean > 0 {
            lines.push(format!("直すところの無い{clean}直は「{PUSH_LABEL}」で送れます(エラーのある直は送らずに、この帯に残します)。"));
        }
        lines.push("「直せないまま引き継ぐ」を押すと、引き継いだ人として記録したうえで入力を始められます。".into());
        lines.push("引き継いでも消えません ── 共有へ出るまで、この知らせは出続けます。".into());
        lines.join("\n")
    }

    pub fn notes(&self) -> Vec<String> {
        self.left.iter().filter_map(Left::note).collect()
    }

    pub fn json(&self) -> J {
        let first = self.left.first().map_or(String::new(), |l| about(&l.key.0, &l.key.2));
        let more = if self.left.len() > 1 { format!(" ほか{}直", self.left.len() - 1) } else { String::new() };
        let actions: &[&str] = match &self.left[..] {
            [] => &[],
            left if left.iter().any(|l| !l.problems.is_empty() || l.failed) => &["push", "take"],
            _ => &["push"],
        };
        let problems: Vec<String> = self.left.iter().flat_map(|l| l.problems.iter().map(move |p| format!("{} {p}", l.name()))).collect();
        json!({"blocked": self.blocked, "any_left": !self.left.is_empty(), "all_clean": !self.left.is_empty() && self.left.iter().all(|l| l.problems.is_empty()), "message": self.message(), "about": first + &more,
            "who": "前の直", "why_line": WHY_LINE, "why_more": WHY_MORE, "push_label": PUSH_LABEL, "actions": actions, "problems": problems, "notes": self.notes(), "left": self.left.iter().map(Left::json).collect::<Vec<_>>()})
    }
}

/// 3日以上 放置の直を、入口が読むファイルへ。中身が同じなら書かない
pub fn write_overdue(path: &str, left: &[Left], today: NaiveDate) {
    const DAYS: i64 = 3;
    if path.is_empty() {
        return;
    }
    let items: Vec<J> = left.iter().filter(|l| !l.problems.is_empty()).filter_map(|l| {
        let days = (today - day_of(&l.key.0)?).num_days();
        (days >= DAYS).then(|| json!({"report_date": l.key.0, "line": l.key.1, "shift": l.key.2, "key_text": l.name(), "workers": l.workers, "days": days}))
    }).collect();
    let (body, path) = (dumps_indent(&json!({"days": DAYS, "items": items}), 1), std::path::Path::new(path));
    if std::fs::read_to_string(path).is_ok_and(|kept| kept.replace("\r\n", "\n") == body) {
        return;
    }
    let temp = crate::pyos::with_suffix(path, ".tmp");
    let done = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&temp, &body)).and_then(|()| std::fs::rename(&temp, path));
    if let Err(e) = done {
        log::error("nippou.services.handover", &format!("放置の直を入口へ書けませんでした: {e}"));
    }
}

// -------------------------------------------------------------- 動線の帯
/// いまの直の進みぐあい
pub struct Progress<'a> {
    pub worker: &'a str,
    pub rows: usize,
    pub pages: usize,
    pub findings: usize,
    pub unsent: usize,
    pub recall: bool,
    pub left: Option<i64>,
    pub warn: i64,
}

pub fn flow(p: &Progress) -> J {
    let (saved, near) = (p.pages > 0, p.left.is_none_or(|m| m <= p.warn));
    let verify = match (saved, p.findings) {
        (false, _) => "保存してから(直の終わりに)".into(),
        (_, 0) => "指摘なし".into(),
        (_, n) => format!("直すところが{n}件"),
    };
    let push = match (saved, p.unsent) {
        (false, _) => "直の終わりに1回".into(),
        (_, 0) => "渡し済み".into(),
        (_, n) => format!("未保存 {n}ページ"),
    };
    let keep = if saved { format!("{}ページ 保存済み", p.pages) } else { "押すたび + 自動保存".into() };
    let steps = [
        ("worker", "作業者", "「作業者を選ぶ」から".to_string(), !strip(p.worker).is_empty(), "/", "日報入力へ", "open-staff"),
        ("rows", "日報を入力", "上の行から順に".into(), p.rows > 0, "/", "日報入力へ", ""),
        ("save", "保存(この端末)", keep, saved, "/", "日報入力へ", "save"),
        ("verify", "確かめる", verify, saved && p.findings == 0, "/", "日報入力へ", "check-shift"),
        ("push", "共有へ保存", push, saved && p.unsent == 0, "/settings", "設定・管理者へ", "push"),
    ];
    let current = steps.iter().position(|s| !s.3).filter(|i| near || *i < 3);
    let headline = match current.map(|i| steps[i].1) {
        _ if p.recall => "過去データを開いています。下の順序は、いまの直のものです".into(),
        None if near => "この直はここまで済んでいます。お疲れさまでした".into(),
        None => "打ったぶんは保存できています。このまま作業を続けてください".into(),
        Some(label) => match p.left.filter(|m| near && *m >= 0) {
            Some(m) => format!("直の終わりまであと{m}分。次にすること: {label}"),
            None => format!("次にすること: {label}"),
        },
    };
    let list: Vec<J> = steps.iter().enumerate().map(|(i, (key, label, note, done, url, action, focus))| {
        let note = if !near && i >= 3 { format!("直の終わりに(あと{}分)", p.left.unwrap_or(0)) } else { note.clone() };
        json!({"key": key, "label": label, "note": note, "done": done, "current": current == Some(i), "url": url, "action": action, "focus": focus})
    }).collect();
    json!({"steps": list, "headline": headline, "paper_note": "印刷は要るときだけ(いつでも「記録を見る」から)", "current": current.map_or("", |i| steps[i].0)})
}

// -------------------------------------------------------------- 直の時刻の出どころ
pub fn times_note(rows: &[ShiftRow]) -> String {
    const NAMES: [(&str, &str); 4] = [("1", "1直"), ("2", "2直"), ("3", "3直"), ("昼", "日勤")];
    let common: Vec<(&str, &ShiftRow)> = chosen(rows, "");
    let of = |key: &str| common.iter().find(|(k, _)| *k == key).map(|(_, r)| (r.start.as_str(), r.end.as_str()));
    let pair = |key: &str| of(key).and_then(|(s, e)| Some((parse_hhmm(s)?, parse_hhmm(e)?, s, e)));
    let bad: Vec<&str> = NAMES.iter().filter(|(k, _)| of(k).is_some_and(|(s, e)| [s, e].iter().any(|v| !strip(v).is_empty() && parse_hhmm(v).is_none()))).map(|n| n.1).collect();
    if !bad.is_empty() {
        return format!("直の時刻が 時:分 の形になっていません({})。その直は控えの時刻で動いています ── 設定・管理者 →「マスタ」→「表を見る / 直す」の 時間用 を 07:00 の形に直してください。", bad.join("・"));
    }
    let minutes = |t: chrono::NaiveTime| (t - chrono::NaiveTime::MIN).num_minutes();
    let gaps: Vec<String> = (0..3).filter_map(|i| {
        let ((key, name), (next, next_name)) = (NAMES[i], NAMES[(i + 1) % 3]);
        let ((_, end, ..), (start, ..)) = (pair(key)?, pair(next)?);
        let gap = (minutes(start) - minutes(end)).rem_euclid(super::DAY);
        (gap > 0 && gap < (minutes(end) - minutes(start)).rem_euclid(super::DAY)).then(|| format!("{name}の終わり {} と {next_name}の始まり {} の間({gap}分)", end.format("%H:%M"), start.format("%H:%M")))
    }).collect();
    if !gaps.is_empty() {
        return format!("直と直の間に隙間があります({})。隙間の時刻は直の決め方が画面ごとに食い違います ── 設定・管理者 →「マスタ」→「表を見る / 直す」の 時間用 を、隙間が無いように直してください(重なりは構いません)。", gaps.join("、"));
    }
    let missing: Vec<&str> = NAMES[..3].iter().filter(|(k, _)| pair(k).is_none()).map(|n| n.1).collect();
    if missing.is_empty() { String::new() } else { format!("直の時間をマスタから読めていません({})。いまは控えの時刻で動いています ── 設定・管理者の「時間マスタを取り込む」を押してください。", missing.join("・")) }
}

// -------------------------------------------------------------- ほかの端末
/// `told` は、この端末が見つけたこと(`seen` と `replaced`)
pub fn other_terminal(told: &J, date: &str, shift: &str, recall: bool, clock: &Clock, now: NaiveDateTime) -> J {
    let (seen, replaced) = (&told["seen"], &told["replaced"]);
    let text = |v: &J, name: &str| v[name].as_str().unwrap_or("").to_string();
    let when = |v: &J| iso_datetime(&text(v, "saved_at")).map_or_else(|| text(v, "saved_at"), |t| moment(t, now));
    let made = |kind: &str, v: &J, say: &dyn Fn(&str, &str) -> String| {
        let (pc, at) = (text(v, "pc"), when(v));
        json!({"shown": true, "kind": kind, "pc": pc, "at": at, "text": say(&pc, &at)})
    };
    let clock_of = |v: &J| v["at"].as_f64().unwrap_or(0.0);
    // 同じ時刻のものが並んだら、先のもの(Python の max と同じ)
    let latest = seen["unknown"].as_array().into_iter().flatten().reduce(|a, b| if text(b, "saved_at") > text(a, "saved_at") { b } else { a });
    if let Some(page) = latest.filter(|_| replaced.is_null() || clock_of(seen) > clock_of(replaced)) {
        return made("conflict", page, &|pc, at| format!("この直は ほかの端末({pc})でも入力されています({at} に保存)。この端末で保存すると、向こうで打った行をこの画面の中身で置き換えます。どちらの端末で打つか、向こうの人と決めてください。"));
    }
    if !replaced.is_null() {
        return made("replaced", replaced, &|pc, at| format!("この直の、ほかの端末({pc}・{at} に保存)で打った行を、この端末の中身で置き換えました。向こうで打った行が要るなら、向こうの人と確かめてください。"));
    }
    let open = || day_of(date).and_then(|d| clock.input_close_at(shift, d)).is_some_and(|close| now < close);
    if recall && !seen["latest_other"].is_null() && open() {
        return made("busy", &seen["latest_other"], &|pc, at| format!("この直は いま {pc} の端末で入力中です(最後の保存 {at})。ここで直して保存しても、向こうが続けて保存すると、ここで直した中身は向こうの中身で置き換わります。直すのは直が終わってからにするか、向こうの人に伝えてください。"));
    }
    json!({"shown": false, "kind": "", "pc": "", "at": "", "text": ""})
}
