//! 出来事の記録(土4)。
//!
//! 前半は決まり(元: `tools/nippou/nippou/logic/event_log.py`)、後半は置き場所と読み書き(元: `services/event_log.py`)。
//! 1日・1台で1本のファイルに1行ずつ足す。Python と Rust が同じファイルに足してよい形にしてある。
//!
//! Python の例外の追いかけ(`where_in_code` `describe_exception`)と、裏で書くスレッドは、画面をつなぐときに決める

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeDelta};
use serde_json::{json, Map, Value as J};

use crate::action_labels::ACTION_LABELS;
use crate::log_names as names;
use crate::pyjson::{dumps, py_str};
use crate::pynum::strip;
use crate::pyos::os_text;
use crate::pystr::{head, squeeze};

pub type Record = Map<String, J>;

/// (種類, 番号の頭, 呼び名)
const KINDS: [(&str, char, &str); 6] = [("error", 'E', "エラー"), ("client", 'C', "画面のエラー"), ("warn", 'W', "警告"),
    ("refused", 'R', "断り"), ("op", 'O', "操作"), ("info", 'I', "記録")];
const ALPHABET: &[u8] = b"234679ACDEFGHJKMNPQRTUVWXYZ";
pub const STATUSES: [(&str, &str); 3] = [("open", "未着手"), ("doing", "対策中"), ("done", "対策済")];
pub const WHY_COUNT: usize = 5;
const NOTE_MAX: usize = 400;
const SECRET_WORDS: [&str; 6] = ["password", "passwd", "token", "secret", "合言葉", "パスワード"];
/// 管理者パスワードを変えるときの鍵。文字の値だけ伏せる
const CHANGE_KEYS: [&str; 3] = ["current", "new", "confirm"];
const INPUT_MAX_ITEMS: usize = 40;
const INPUT_MAX_LEN: usize = 80;
const MESSAGE_MAX: usize = 500;
const TRACE_MAX: usize = 8000;

fn kind_label(kind: &str) -> Option<&'static str> {
    KINDS.iter().find(|k| k.0 == kind).map(|k| k.2)
}

/// 絞り込みの範囲(鍵・名前・種類)。初めは先頭
pub const SCOPES: [(&str, &str, &[&str]); 3] = [
    ("errors", "エラーだけ", &["error", "client"]), ("problems", "エラー・警告・断り", &["error", "client", "warn", "refused"]), ("all", "操作も全部", &["error", "client", "warn", "refused", "op", "info"]),
];

fn scope(name: &str) -> &'static [&'static str] {
    SCOPES.iter().find(|s| s.0 == name).unwrap_or(&SCOPES[0]).2
}

// ------------------------------------------------------------------ Python の `dict.get` と真偽
fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64() != Some(0.0),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(o) => !o.is_empty(),
    }
}
/// `str(値 or "")`
fn or_empty(v: Option<&J>) -> String {
    v.filter(|v| truthy(v)).map_or_else(String::new, py_str)
}
/// `str(rec.get(鍵, ""))`
fn text(rec: &Record, key: &str) -> String {
    rec.get(key).map_or_else(String::new, py_str)
}
/// `rec.get(鍵, "")`
fn raw(rec: &Record, key: &str) -> J {
    rec.get(key).cloned().unwrap_or_else(|| json!(""))
}
/// `rec.get(a) or rec.get(b, "")`
fn either(rec: &Record, a: &str, b: &str) -> J {
    rec.get(a).filter(|v| truthy(v)).cloned().unwrap_or_else(|| raw(rec, b))
}
fn kind_of(rec: &Record) -> &str {
    rec.get("kind").and_then(J::as_str).unwrap_or("")
}

// ------------------------------------------------------------------ 決まり
/// 番号を配る人。同じ分のあいだは、同じ番号を2度出さない
#[derive(Default)]
pub struct Ids(Mutex<(String, HashSet<String>)>);

impl Ids {
    /// `pick(n)` は 0〜n-1 のどれか
    pub fn new_id(&self, kind: &str, now: NaiveDateTime, mut pick: impl FnMut(usize) -> usize) -> String {
        let mark = KINDS.iter().find(|k| k.0 == kind).map_or('X', |k| k.1);
        let start = format!("{mark}{}-", now.format("%m%d-%H%M"));
        let minute = now.format("%m%d%H%M").to_string();
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.0 != minute {
            *held = (minute, HashSet::new());
        }
        let mut id = String::new();
        for _ in 0..64 {
            id = start.clone();
            id.extend((0..3).map(|_| ALPHABET[pick(ALPHABET.len())] as char));
            if !held.1.contains(&id) {
                break;
            }
        }
        held.1.insert(id.clone());
        id
    }
}

pub fn kind_of_status(status: i64) -> &'static str {
    match status {
        500.. => "error",
        400..=499 => "refused",
        _ => "op",
    }
}

pub fn is_secret(key: &str) -> bool {
    let low = key.to_lowercase();
    SECRET_WORDS.iter().any(|w| low.contains(w))
}

/// 送った中身を、短く・伏せて残す形にする
pub fn summarize_input(data: &J) -> Record {
    struct Out {
        found: Record,
        overflow: usize,
    }
    fn put(out: &mut Out, path: &str, value: &str) {
        if out.found.len() >= INPUT_MAX_ITEMS {
            out.overflow += 1;
            return;
        }
        out.found.insert(path.into(), json!(clip(&squeeze(value), INPUT_MAX_LEN)));
    }
    fn walk(out: &mut Out, value: &J, path: &str, depth: u32) {
        let leaf = path.rsplit('.').next().unwrap_or("");
        if !path.is_empty() && (is_secret(leaf) || (CHANGE_KEYS.contains(&leaf) && value.is_string())) {
            if !matches!(value, J::Null) && value.as_str() != Some("") {
                put(out, path, "***");
            }
            return;
        }
        match value {
            J::Object(o) if depth >= 4 => put(out, path, &format!("({}項目)", o.len())),
            J::Object(o) => {
                for (k, v) in o {
                    walk(out, v, &if path.is_empty() { k.clone() } else { format!("{path}.{k}") }, depth + 1);
                }
            }
            J::Array(a) if a.is_empty() => {}
            J::Array(a) if depth >= 4 || a.len() > 12 => put(out, path, &format!("({}件)", a.len())),
            J::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    walk(out, v, &format!("{path}[{i}]"), depth + 1);
                }
            }
            J::Null => {}
            J::String(s) if strip(s).is_empty() => {}
            other => put(out, if path.is_empty() { "値" } else { path }, &py_str(other)),
        }
    }
    let mut out = Out { found: Record::new(), overflow: 0 };
    walk(&mut out, data, "", 0);
    if out.overflow > 0 {
        out.found.insert("…".into(), json!(format!("ほか {} 項目", out.overflow)));
    }
    out.found
}

pub fn clip(text: &str, limit: usize) -> String {
    let cut = head(text, limit);
    if cut.len() == text.len() { text.into() } else { format!("{cut}…") }
}

const EXACT_PAGES: [&str; 9] = ["/", "/gw", "/vc", "/records", "/graph", "/agg", "/settings", "/standard-time", "/print"];

/// 操作の呼び名。いちばん長く合った頭の名前
pub fn label_of(method: &str, path: &str) -> String {
    let method = method.to_uppercase();
    let (mut best, mut label) = ("", "");
    for &(m, start, name) in ACTION_LABELS {
        let hit = m == method && if EXACT_PAGES.contains(&start) { path == start } else { path.starts_with(start) };
        if hit && start.chars().count() > best.chars().count() {
            (best, label) = (start, name);
        }
    }
    if label.is_empty() { strip(&format!("{method} {path}")).into() } else { label.into() }
}

pub fn request_label(method: &str, path: &str, data: &J) -> String {
    let on = |key: &str| data.get(key).is_some_and(truthy);
    match path {
        "/api/entry/save" if on("draft") => "日報: 打ちかけを置く(ページを移る前)".into(),
        "/api/settings/admin" if data.is_object() => if on("enable") { "管理者モードにする" } else { "管理者モードを解く" }.into(),
        _ => label_of(method, path),
    }
}

const QUIET_PATHS: [&str; 10] = ["/api/health", "/api/alive", "/api/tab/ping", "/api/tab/hide", "/api/tab/release",
    "/api/tab/claim", "/api/progress", "/api/settings/import/progress", "/api/log/client", "/favicon.ico"];
const QUIET_PREFIXES: [&str; 4] = ["/static/", "/sv/", "/sound/", "/api/log/"];

/// 記録に残すか(断り・エラーは必ず。見るだけの細かい呼び出しは残さない)
pub fn should_record(method: &str, path: &str, status: i64, quiet: bool) -> bool {
    if status >= 400 {
        return !(status == 404 && path == "/favicon.ico");
    }
    if quiet || QUIET_PATHS.contains(&path) || QUIET_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    match method.to_uppercase().as_str() {
        "GET" => !path.starts_with("/api/"),
        "POST" | "PUT" | "DELETE" => true,
        _ => false,
    }
}

pub fn key_text(recall: bool, report_date: &str, line: &str, shift: &str, page: &J) -> String {
    let parts: Vec<&str> = [report_date, line, shift].into_iter().filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    let page = if recall && truthy(page) { format!(" ページ{}", py_str(page)) } else { String::new() };
    parts.join(" ") + &page
}

pub const FIELDS: [&str; 24] = ["id", "at", "kind", "terminal", "screen", "action", "label", "status", "message", "cause",
    "where", "line", "key", "recall", "admin", "tab", "request", "ms", "logger", "version", "input", "crumbs", "trace", "count"];

/// 1件の形に揃える
pub fn make(kind: &str, at: NaiveDateTime, id: String, fields: &Record) -> Record {
    let mut rec: Record = FIELDS.iter().map(|f| (f.to_string(), json!(""))).collect();
    rec["id"] = json!(id);
    rec["at"] = json!(at.format("%Y-%m-%dT%H:%M:%S%.3f").to_string());
    rec["kind"] = json!(kind);
    for (name, value) in fields {
        if let Some(cell) = rec.get_mut(name).filter(|_| !value.is_null()) {
            *cell = value.clone();
        }
    }
    if !truthy(&rec["label"]) && truthy(&rec["action"]) {
        let action = text(&rec, "action");
        let (method, path) = action.split_once(' ').unwrap_or((&action, ""));
        rec["label"] = json!(label_of(method, path));
    }
    for (name, limit) in [("message", MESSAGE_MAX), ("trace", TRACE_MAX)] {
        rec[name] = json!(clip(&or_empty(rec.get(name)), limit));
    }
    rec
}

/// 記録の時刻を読む(`2026-08-01` か `2026-08-01T09:05[:06[.789]]`。記録に入る形だけ)
pub fn parse_at(text: &str) -> Option<NaiveDateTime> {
    if text.len() == 10 {
        return NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0);
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f"].iter()
        .find_map(|f| NaiveDateTime::parse_from_str(text, f).ok())
}

fn at_of(rec: &Record) -> Option<NaiveDateTime> {
    parse_at(rec.get("at")?.as_str()?)
}

pub fn is_problem(rec: &Record) -> bool {
    scope("problems").contains(&kind_of(rec))
}

/// 一覧に出す分。新しい順
pub fn select<'a>(records: &'a [Record], scope_name: &str, terminal: &str, needle: &str, limit: usize) -> Vec<&'a Record> {
    let (kinds, needle) = (scope(scope_name), strip(needle).to_lowercase());
    let hay = |r: &Record| ["id", "message", "cause", "label", "action", "key", "screen", "where"].map(|k| text(r, k)).join(" ").to_lowercase();
    let mut out: Vec<&Record> = records.iter()
        .filter(|r| kinds.contains(&kind_of(r)))
        .filter(|r| terminal.is_empty() || r.get("terminal").and_then(J::as_str) == Some(terminal))
        .filter(|r| needle.is_empty() || hay(r).contains(&needle))
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(text(r, "at")));
    out.truncate(limit);
    out
}

/// その前後の動き(同じ端末・同じタブ)
pub fn timeline<'a>(records: &'a [Record], target: &'a Record) -> Vec<&'a Record> {
    let Some(at) = at_of(target) else {
        return vec![target];
    };
    let (start, end) = (at - TimeDelta::minutes(30), at + TimeDelta::minutes(5));
    let (tab, terminal) = (or_empty(target.get("tab")), or_empty(target.get("terminal")));
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for rec in records.iter().filter(|r| r.get("id") != target.get("id")) {
        let theirs = rec.get("terminal").and_then(J::as_str).unwrap_or("\0");
        let other = or_empty(rec.get("tab"));
        if (!terminal.is_empty() && !theirs.is_empty() && theirs != terminal) || (!tab.is_empty() && !other.is_empty() && other != tab) {
            continue;
        }
        match at_of(rec) {
            Some(t) if t >= start && t <= at => before.push((t, rec)),
            Some(t) if t > at && t <= end => after.push((t, rec)),
            _ => {}
        }
    }
    before.sort_by_key(|p| p.0);
    after.sort_by_key(|p| p.0);
    let skip = before.len().saturating_sub(30);
    before[skip..].iter().map(|p| p.1).chain([target]).chain(after.iter().take(5).map(|p| p.1)).collect()
}

fn clean_note(v: Option<&J>) -> String {
    head(strip(&or_empty(v)), NOTE_MAX).into()
}

/// 「なぜ」の書き込みを、残す形に揃える
pub fn clean_analysis(body: &Record) -> Record {
    let mut whys: Vec<String> = body.get("whys").and_then(J::as_array).into_iter().flatten().take(WHY_COUNT).map(|w| clean_note(Some(w))).collect();
    whys.resize(WHY_COUNT, String::new());
    let status = body.get("status").and_then(J::as_str).filter(|s| STATUSES.iter().any(|x| x.0 == *s)).unwrap_or("open");
    let mut out = Record::new();
    out.insert("whys".into(), json!(whys));
    out.insert("measure".into(), json!(clean_note(body.get("measure"))));
    out.insert("status".into(), json!(status));
    out.insert("by".into(), json!(head(&clean_note(body.get("by")), 40)));
    out
}

fn is_generic(message: &str) -> bool {
    message.contains("エラー番号")
}

/// 一覧に出す1行。中身の無い知らせなら、例外の文
pub fn headline(rec: &Record) -> String {
    let (message, cause) = (or_empty(rec.get("message")), or_empty(rec.get("cause")));
    if (is_generic(&message) && !cause.is_empty()) || message.is_empty() { cause } else { message }
}

pub fn step_text(rec: &Record) -> String {
    let when = at_of(rec).map_or_else(String::new, |t| t.format("%H:%M:%S").to_string());
    let kind = kind_of(rec);
    let label = kind_label(kind).unwrap_or(kind);
    let has = |k: &str| rec.get(k).is_some_and(truthy);
    let mut what = ["label", "action"].iter().find(|k| has(k)).map_or_else(|| kind_label(kind).unwrap_or("").into(), |k| text(rec, k));
    let mut tail = match kind {
        "op" => String::new(),
        _ if has("message") || has("cause") => format!(" → {label}: {}", clip(&headline(rec), 160)),
        _ => format!(" → {label}"),
    };
    if matches!(kind, "warn" | "info") && !has("label") {
        what = text(rec, "message");
        tail = format!(" ({label})");
    }
    strip(&format!("{when} {what}{tail}")).into()
}

pub fn why_hint(rec: &Record) -> String {
    let get = |k: &str| or_empty(rec.get(k));
    let mut parts = Vec::new();
    let label = or_empty(Some(&either(rec, "label", "action")));
    if !label.is_empty() {
        parts.push(format!("「{label}」の途中で"));
    }
    let message = get("message");
    if !message.is_empty() && !is_generic(&message) {
        parts.push(format!("「{}」と出た。", clip(&message, 80)));
    }
    if !get("cause").is_empty() {
        parts.push(format!("直接には {}", clip(&get("cause"), 120)));
    }
    if !get("where").is_empty() {
        parts.push(format!("(コードの {})", get("where")));
    }
    parts.join(" ")
}

fn status_label(status: &J) -> &'static str {
    status.as_str().and_then(|s| STATUSES.iter().find(|x| x.0 == s)).map_or("", |x| x.1)
}

/// 1件の詳しい紙
pub fn sheet(target: &Record, steps: &[&Record], analysis: Option<&Record>) -> J {
    let at = at_of(target).map_or_else(|| raw(target, "at"), |t| json!(t.format("%Y/%m/%d %H:%M:%S").to_string()));
    let yes = |k: &str| json!(if target.get(k).is_some_and(truthy) { "はい" } else { "" });
    let list = |rows: &[(&str, J)]| -> J {
        rows.iter().filter(|(_, v)| truthy(v)).map(|(k, v)| json!({"label": k, "value": py_str(v)})).collect()
    };
    let kind = kind_label(kind_of(target)).map_or_else(|| raw(target, "kind"), |l| json!(l));
    let empty = Record::new();
    let note = analysis.unwrap_or(&empty);
    let status = note.get("status").cloned().unwrap_or(json!("open"));
    let whys = note.get("whys").filter(|w| truthy(w)).cloned().unwrap_or_else(|| json!(vec![""; WHY_COUNT]));
    let or = |k: &str, other: J| target.get(k).filter(|v| truthy(v)).cloned().unwrap_or(other);
    json!({
        "id": raw(target, "id"),
        "facts": list(&[("番号", raw(target, "id")), ("いつ", at), ("種類", kind), ("どの端末", raw(target, "terminal")),
                        ("どの画面", raw(target, "screen")), ("何をした", either(target, "label", "action")), ("何と出た", raw(target, "message"))]),
        "cause": list(&[("例外", raw(target, "cause")), ("コードの場所", raw(target, "where")), ("記録した所", raw(target, "logger")),
                        ("応答", json!(or_empty(target.get("status"))))]),
        "state": list(&[("ライン", raw(target, "line")), ("開いていた直", raw(target, "key")), ("呼び出し中", yes("recall")),
                        ("管理者モード", yes("admin")), ("版", raw(target, "version"))]),
        "input": or("input", json!({})),
        "crumbs": or("crumbs", json!([])),
        "trace": raw(target, "trace"),
        "steps": steps.iter().map(|r| json!({"id": raw(r, "id"), "text": step_text(r), "kind": raw(r, "kind"),
                                             "is_target": r.get("id") == target.get("id")})).collect::<Vec<_>>(),
        "hint": why_hint(target),
        "analysis": {"whys": whys, "measure": raw(note, "measure"), "status": status, "status_label": status_label(&status),
                     "by": raw(note, "by"), "at": raw(note, "at"), "terminal": raw(note, "terminal")},
    })
}

const CSV_HEADER: [&str; 25] = ["番号", "日時", "種類", "端末", "画面", "操作", "応答", "何と出た", "例外", "コードの場所", "ライン",
    "開いていた直", "呼び出し中", "管理者モード", "版", "送った中身", "なぜ1", "なぜ2", "なぜ3", "なぜ4", "なぜ5", "対策", "状態", "書いた人", "書いた日時"];

pub fn csv_row(rec: &Record, analysis: Option<&Record>) -> Vec<String> {
    let empty = Record::new();
    let note = analysis.unwrap_or(&empty);
    let mut whys: Vec<String> = note.get("whys").and_then(J::as_array).into_iter().flatten().map(py_str).collect();
    whys.resize(WHY_COUNT.max(whys.len()), String::new());
    whys.truncate(WHY_COUNT);
    let yes = |k: &str| if rec.get(k).is_some_and(truthy) { "はい" } else { "" }.to_string();
    let sent = rec.get("input").and_then(J::as_object).into_iter().flatten().map(|(k, v)| format!("{k}={}", py_str(v))).collect::<Vec<_>>().join("; ");
    let mut row = vec![text(rec, "id"), at_of(rec).map_or_else(|| text(rec, "at"), |t| t.format("%Y/%m/%d %H:%M:%S").to_string()),
        kind_label(kind_of(rec)).map_or_else(|| text(rec, "kind"), Into::into), text(rec, "terminal"), text(rec, "screen"),
        py_str(&either(rec, "label", "action")), or_empty(rec.get("status")), text(rec, "message"), text(rec, "cause"), text(rec, "where"),
        text(rec, "line"), text(rec, "key"), yes("recall"), yes("admin"), text(rec, "version"), sent];
    row.extend(whys);
    row.extend([text(note, "measure"), status_label(&raw(note, "status")).into(), text(note, "by"), text(note, "at")]);
    row
}

pub fn list_row(rec: &Record, analysis: Option<&Record>) -> J {
    let empty = Record::new();
    let note = analysis.unwrap_or(&empty);
    let at = at_of(rec).map_or_else(|| text(rec, "at"), |t| t.format("%m/%d %H:%M:%S").to_string());
    let status = raw(note, "status");
    json!({"id": raw(rec, "id"), "at": at, "kind": raw(rec, "kind"), "kind_label": kind_label(kind_of(rec)).unwrap_or(""),
           "terminal": raw(rec, "terminal"), "screen": raw(rec, "screen"), "label": either(rec, "label", "action"),
           "message": clip(&headline(rec), 160), "count": rec.get("count").filter(|v| truthy(v)).cloned().unwrap_or(json!("")),
           "status_label": status_label(&status), "status": status})
}

// ------------------------------------------------------------------ 置き場所と読み書き
pub const KEEP_DAYS: i64 = 180;
pub const RETRY: Duration = Duration::from_secs(300);
pub const READ_LIMIT: usize = 50_000;

#[derive(Default)]
struct Fallback {
    reason: String,
    since: Option<Instant>,
}

/// 出来事の置き場所。`want` = 決めた所、`local` = この PC の中(決めた所に書けないとき)
pub struct Store {
    want: PathBuf,
    local: PathBuf,
    terminal: String,
    fallback: Mutex<Fallback>,
}

/// Python の `str.splitlines()`
pub(crate) fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
}

fn files(folder: &Path, start: &str, end: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten()
        .filter(|e| { let n = e.file_name().to_string_lossy().into_owned(); n.len() >= start.len() + end.len() && n.starts_with(start) && n.ends_with(end) })
        .map(|e| e.path()).collect();
    found.sort();
    found
}

impl Store {
    pub fn new(want: &Path, local: &Path, terminal: &str) -> Self {
        let terminal = if terminal.is_empty() { "この端末" } else { terminal };
        Self { want: want.into(), local: local.into(), terminal: terminal.into(), fallback: Mutex::default() }
    }

    /// 決めた所に書けていない理由(書けていれば空)
    pub fn problem(&self) -> String {
        self.fallback.lock().unwrap_or_else(|e| e.into_inner()).reason.clone()
    }

    /// 1件足す。決めた所に書けなければ、この PC の中へ(5分たつまでは決めた所を試さない)
    fn append(&self, name: &str, item: &Record) -> std::io::Result<()> {
        let line = os_text(&(dumps(&J::Object(item.clone())) + "\n"));
        let write = |folder: &Path| -> std::io::Result<()> {
            std::fs::create_dir_all(folder)?;
            std::fs::OpenOptions::new().append(true).create(true).open(folder.join(name))?.write_all(line.as_bytes())
        };
        let (want, local) = (names::tool_dir(&self.want), names::tool_dir(&self.local));
        if want != local {
            let mut state = self.fallback.lock().unwrap_or_else(|e| e.into_inner());
            if !state.since.is_some_and(|t| t.elapsed() < RETRY) {
                match write(&want) {
                    Ok(()) => {
                        *state = Fallback::default();
                        return Ok(());
                    }
                    Err(e) => {
                        let reason = format!("{} に書けません({})", want.display(), crate::pyos::open_text(&e, &want));
                        *state = Fallback { reason, since: Some(Instant::now()) };
                    }
                }
            }
        }
        write(&local)
    }

    pub fn record(&self, rec: &Record, now: NaiveDateTime) -> std::io::Result<()> {
        let terminal = or_empty(rec.get("terminal"));
        let day = at_of(rec).unwrap_or(now).date();
        self.append(&names::event_name(day, if terminal.is_empty() { &self.terminal } else { &terminal }), rec)
    }

    pub fn save_analysis(&self, event_id: &str, body: &Record, now: NaiveDateTime) -> std::io::Result<Record> {
        let mut note = clean_analysis(body);
        note.insert("id".into(), json!(event_id));
        note.insert("at".into(), json!(now.format("%Y-%m-%dT%H:%M:%S").to_string()));
        note.insert("terminal".into(), json!(self.terminal));
        self.append(&names::note_name(&self.terminal), &note)?;
        Ok(note)
    }

    fn bases(&self) -> Vec<&Path> {
        let mut out = vec![self.want.as_path()];
        if self.local != self.want {
            out.push(&self.local);
        }
        out
    }

    /// 古い記録を片付ける(この端末の分だけ)。消した数
    pub fn purge(&self, today: NaiveDate) -> usize {
        let (limit, end) = (today - TimeDelta::days(KEEP_DAYS), format!("_{}.jsonl", names::safe(&self.terminal)));
        let places = self.bases().into_iter().flat_map(names::event_places);
        places.flat_map(|(folder, prefix)| files(&folder, prefix, &end))
            .filter(|p| names::event_date(&crate::pyos::file_name(p)).is_some_and(|d| d < limit))
            .filter(|p| std::fs::remove_file(p).is_ok()).count()
    }

    pub fn files_between(&self, start: NaiveDate, end: NaiveDate) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        self.bases().into_iter().flat_map(names::event_places)
            .flat_map(|(folder, prefix)| files(&folder, prefix, ".jsonl"))
            .filter(|p| names::event_date(&crate::pyos::file_name(p)).is_some_and(|d| d >= start && d <= end))
            .filter(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
            .collect()
    }

    pub fn load(&self, start: NaiveDate, end: NaiveDate) -> Vec<Record> {
        let mut seen = HashSet::new();
        read_lines(&self.files_between(start, end)).into_iter().filter(|r| {
            let id = text(r, "id");
            id.is_empty() || seen.insert(id)
        }).collect()
    }

    /// 番号で探す。(見つかった1件, その前後の日の記録)
    pub fn find(&self, event_id: &str, today: NaiveDate) -> (Option<Record>, Vec<Record>) {
        let Some(day) = date_from_id(event_id, today) else {
            return (None, Vec::new());
        };
        let records = self.load(day - TimeDelta::days(1), day + TimeDelta::days(1));
        (records.iter().find(|r| r.get("id").and_then(J::as_str) == Some(event_id)).cloned(), records)
    }

    /// 番号ごとの、いちばん新しい「なぜ」
    pub fn analyses(&self) -> HashMap<String, Record> {
        let paths: Vec<PathBuf> = self.bases().into_iter().flat_map(names::note_places)
            .flat_map(|(folder, prefix)| files(&folder, prefix, ".jsonl")).collect();
        let mut latest: HashMap<String, Record> = HashMap::new();
        for item in read_lines(&paths) {
            let id = text(&item, "id");
            if !id.is_empty() && latest.get(&id).is_none_or(|old| text(&item, "at") >= text(old, "at")) {
                latest.insert(id, item);
            }
        }
        latest
    }

    /// まだ対策済みでないエラーの数
    pub fn open_errors(&self, days: i64, today: NaiveDate) -> usize {
        let notes = self.analyses();
        self.load(today - TimeDelta::days(days - 1), today).iter()
            .filter(|r| scope("errors").contains(&kind_of(r)))
            .filter(|r| notes.get(&text(r, "id")).and_then(|n| n.get("status")).and_then(J::as_str) != Some("done")).count()
    }

    /// 一覧を CSV に(BOM 付き UTF-8・CRLF)
    pub fn export_csv(&self, records: &[&Record], notes: &HashMap<String, Record>, now: NaiveDateTime) -> std::io::Result<PathBuf> {
        let mut text_out = String::from("\u{feff}");
        push_csv(&mut text_out, &CSV_HEADER);
        for rec in records {
            push_csv(&mut text_out, &csv_row(rec, notes.get(&text(rec, "id"))));
        }
        for base in [&self.want, &self.local] {
            let folder = names::tool_dir(base).join(names::EXPORT_DIR);
            let path = folder.join(names::export_name(now));
            if std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, &text_out)).is_ok() {
                return Ok(path);
            }
        }
        Err(std::io::Error::other("CSVを書けるフォルダがありません"))
    }
}

fn push_csv<S: AsRef<str>>(out: &mut String, cells: &[S]) {
    let shown: Vec<String> = cells.iter().map(|c| {
        let c = c.as_ref();
        if c.contains([',', '"', '\r', '\n']) { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.into() }
    }).collect();
    *out += &(shown.join(",") + "\r\n");
}

fn read_lines(paths: &[PathBuf]) -> Vec<Record> {
    let mut out = Vec::new();
    for path in paths {
        // UTF-8 でないファイルは、Python では例外になる。1本のせいで全部が見えなくならないように飛ばす
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        out.extend(split_lines(&content).map(strip).filter(|l| !l.is_empty()).filter_map(|l| match serde_json::from_str(l) {
            Ok(J::Object(o)) => Some(o),
            _ => None,
        }));
    }
    let skip = out.len().saturating_sub(READ_LIMIT);
    out.split_off(skip)
}

/// 番号(`E0801-0905-ABC`)の日付。先の日付になるなら去年
pub fn date_from_id(id: &str, today: NaiveDate) -> Option<NaiveDate> {
    let b = id.as_bytes();
    if b.len() < 6 || !b[0].is_ascii_uppercase() || !b[1..5].iter().all(u8::is_ascii_digit) || b[5] != b'-' {
        return None;
    }
    let two = |i: usize| ((b[i] - b'0') * 10 + b[i + 1] - b'0') as u32;
    let day = NaiveDate::from_ymd_opt(today.year(), two(1), two(3))?;
    if day <= today + TimeDelta::days(1) { Some(day) } else { day.with_year(today.year() - 1) }
}

pub fn terminals(records: &[Record]) -> Vec<String> {
    let mut out: Vec<String> = records.iter().filter(|r| r.get("terminal").is_some_and(truthy)).map(|r| text(r, "terminal")).collect();
    out.sort();
    out.dedup();
    out
}
