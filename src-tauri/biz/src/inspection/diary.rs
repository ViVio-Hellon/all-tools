//! 点検表の記録: 動作のログ(1日1本)と、出来事(1日1本の JSON の行)。元: `core/logging_utils.py` `core/event_log.py`
//!
//! - 保存先は大設定ではなく点検表の設定(`log_dir`)。書けないときは、この PC の中に残す(5分ごとに試し直す)
//! - 共有に置くときは、名前に PC と利用者を入れて、ほかの PC のぶんと混ざらないようにする

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, NaiveDateTime, TimeDelta};
use serde_json::{json, Map, Value as J};

use super::conf::text_or_empty;
use super::out::{fresh_ref, Fields};
use crate::log::{self, Level};
use crate::pyjson::{dumps, py_str};
use crate::pyjson_read::loads;
use crate::pynum::strip;
use crate::pyos::{self, os_text, strerror};
use crate::pypath::{confirmed_missing, normpath};
use crate::pystr::head;

const TOOL: &str = "inspection";
pub const KEY_DIR: &str = "log_dir";
pub const KEY_KEEP: &str = "log_keep_days";
const DEFAULT_KEEP: i64 = 90;
pub const KEEP: (i64, i64) = (7, 3650);
const RETRY: Duration = Duration::from_secs(300);
const MAX_TEXT: usize = 4000;

/// 出来事1件
pub type Entry = Map<String, J>;

#[derive(Default)]
struct Target {
    requested: String,
    dir: Option<PathBuf>,
    fallback: String,
    retry_at: Option<Instant>,
    keep: i64,
    settings_error: String,
    /// 開いたままのファイル
    open: Option<(PathBuf, File)>,
}

pub struct Diary {
    local: PathBuf,
    settings: PathBuf,
    version: String,
    hints: J,
    pc: String,
    user: String,
    target: Mutex<Target>,
    writing: Mutex<()>,
}

fn safe(text: &str) -> String {
    let (mut out, mut before) = (String::new(), false);
    for c in text.chars() {
        let good = c.is_ascii_alphanumeric() || "._-".contains(c);
        if good {
            out.push(c);
        } else if !before {
            out.push('-');
        }
        before = !good;
    }
    let cut = out.trim_matches('-');
    if cut.is_empty() { "unknown".into() } else { cut.into() }
}

fn user_name() -> String {
    let named = ["LOGNAME", "USER", "LNAME", "USERNAME"].iter().find_map(|n| std::env::var(n).ok().filter(|t| !t.is_empty()));
    #[cfg(unix)]
    let named = named.or_else(|| {
        let id = std::fs::read_to_string("/proc/self/status").ok()?.lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next().map(String::from))?;
        std::fs::read_to_string("/etc/passwd").ok()?.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|p| p.get(2) == Some(&id.as_str())).map(|p| p[0].to_string())
    });
    named.unwrap_or_else(|| "unknown".into())
}

pub fn keep_days(v: Option<&J>) -> i64 {
    v.and_then(py_int).map_or(DEFAULT_KEEP, |n| n.clamp(KEEP.0, KEEP.1))
}

/// Python の `int(値)`
pub fn py_int(v: &J) -> Option<i64> {
    match v {
        J::Bool(b) => Some(i64::from(*b)),
        J::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        J::String(s) => strip(s).replace('_', "").parse().ok(),
        _ => None,
    }
}

pub fn normalize_dir(v: Option<&J>) -> String {
    let text = text_or_empty(v);
    let text = strip(strip(&text).trim_matches('"'));
    if text.is_empty() { String::new() } else { normpath(text) }
}

fn tool_dir(base: &Path) -> PathBuf {
    base.join(TOOL)
}

fn why(e: &io::Error) -> String {
    format!("{} ({})", strerror(e), e.raw_os_error().unwrap_or(0))
}

fn clip(v: J) -> J {
    match v {
        J::String(s) if head(&s, MAX_TEXT).len() < s.len() => json!(format!("{}…(省略)", head(&s, MAX_TEXT))),
        v => v,
    }
}

struct Named {
    day: NaiveDate,
    owner: Option<String>,
}

/// `inspection_events_20260801_PC_user.jsonl` を分ける。`events` の側か、動作のログの側か
fn parse_name(name: &str, events: bool, legacy: bool) -> Option<Named> {
    let stem = name.strip_suffix(if events { ".jsonl" } else { ".log" })?;
    let rest = stem.strip_prefix(match (events, legacy) {
        (true, true) => "events_",
        (true, false) => "inspection_events_",
        (false, _) => "inspection_",
    })?;
    let (day, owner) = rest.split_at_checked(8)?;
    let day = day.bytes().all(|b| b.is_ascii_digit()).then(|| NaiveDate::parse_from_str(day, "%Y%m%d").ok()).flatten()?;
    let owner = match owner.strip_prefix('_') {
        None if owner.is_empty() => None,
        Some(o) if o.contains('_') && o.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) => Some(o.to_string()),
        _ => return None,
    };
    Some(Named { day, owner })
}

impl Diary {
    /// `local` は手元の領域の `logs`、`settings` は点検表の設定のファイル
    pub fn new(local: PathBuf, settings: PathBuf, version: &str) -> Arc<Self> {
        let pc = std::env::var("COMPUTERNAME").ok().filter(|t| !t.is_empty()).unwrap_or_else(pyos::host_name);
        Arc::new(Self {
            local, settings, version: version.into(), hints: serde_json::from_str(include_str!("../texts/inspection_hints.json")).unwrap_or_default(),
            pc: if pc.is_empty() { "unknown".into() } else { pc }, user: user_name(),
            target: Mutex::new(Target { keep: DEFAULT_KEEP, ..Target::default() }), writing: Mutex::new(()),
        })
    }

    /// 裏の仕事も含めて、この記録へ書かせるための渡し先
    pub fn sink(self: &Arc<Self>) -> log::Local {
        let me = self.clone();
        Arc::new(move |name, level, text| me.write(name, level, text))
    }

    fn owner(&self) -> String {
        format!("{}_{}", safe(&self.pc), safe(&self.user))
    }

    /// 読めないときは理由(読めない ≠ 無い)
    fn read_settings(&self) -> Result<Map<String, J>, String> {
        let path = &self.settings;
        match pyos::read_text(path) {
            Ok(text) => match loads(&text) {
                Ok(J::Object(o)) => Ok(o),
                Ok(_) => Err(format!("{}: 中身の形が違います", path.display())),
                Err(e) => Err(format!("{}: {e}", path.display())),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_missing(path) => Ok(Map::new()),
            Err(e) => Err(format!("{}: {}", path.display(), pyos::error_text(&e, path))),
        }
    }

    /// そこに書けるか。書けなければ理由
    pub fn check_dir(&self, path: &str) -> Option<String> {
        let full = Path::new(path).is_absolute() || (cfg!(windows) && path.starts_with(['\\', '/']));
        if !full {
            return Some("フルパス(ドライブ名や \\\\サーバ名 から)で指定してください".into());
        }
        let folder = tool_dir(Path::new(path));
        let probe = folder.join(format!(".write-test-{}-{}", self.owner(), std::process::id()));
        std::fs::create_dir_all(&folder).and_then(|_| std::fs::write(&probe, "ok")).and_then(|_| std::fs::remove_file(&probe)).err().map(|e| why(&e))
    }

    fn held(&self) -> MutexGuard<'_, Target> {
        self.target.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolve(&self, t: &mut Target, requested: String) {
        t.requested = requested;
        t.fallback.clear();
        if !t.requested.is_empty() {
            match self.check_dir(&t.requested) {
                None => {
                    t.dir = Some(t.requested.clone().into());
                    return;
                }
                Some(problem) => self.fell(t, problem),
            }
        }
        self.use_local(t);
    }

    fn fell(&self, t: &mut Target, reason: String) {
        t.fallback = reason;
        t.retry_at = Some(Instant::now() + RETRY);
    }

    fn use_local(&self, t: &mut Target) {
        t.dir = Some(self.local.clone());
        let _ = std::fs::create_dir_all(tool_dir(&self.local));
    }

    /// いまの保存先(決まっていなければ、設定を読んで決める)
    fn current(&self, t: &mut Target) -> PathBuf {
        if t.dir.is_none() {
            let settings = self.read_settings();
            t.settings_error = settings.as_ref().err().cloned().unwrap_or_default();
            let settings = settings.unwrap_or_default();
            t.keep = keep_days(settings.get(KEY_KEEP));
            self.resolve(t, normalize_dir(settings.get(KEY_DIR)));
        } else if !t.fallback.is_empty() && t.retry_at.is_none_or(|at| Instant::now() >= at) {
            if self.check_dir(&t.requested).is_none() {
                t.dir = Some(t.requested.clone().into());
                t.fallback.clear();
            } else {
                t.retry_at = Some(Instant::now() + RETRY);
            }
        }
        t.dir.clone().unwrap_or_else(|| self.local.clone())
    }

    /// 書けなくなった。この PC の中へ切り替えたら `true`
    fn fall_back(&self, t: &mut Target, reason: String) -> bool {
        if t.requested.is_empty() || t.dir.as_ref() == Some(&self.local) {
            return false;
        }
        self.fell(t, reason);
        self.use_local(t);
        true
    }

    fn path_for(&self, t: &mut Target, events: bool) -> PathBuf {
        let base = self.current(t);
        let day = Local::now().format("%Y%m%d");
        let stem = if events { format!("{TOOL}_events_{day}") } else { format!("{TOOL}_{day}") };
        let owner = if base == self.local { String::new() } else { format!("_{}", self.owner()) };
        tool_dir(&base).join(format!("{stem}{owner}.{}", if events { "jsonl" } else { "log" }))
    }

    pub fn log_dir(&self) -> PathBuf {
        tool_dir(&self.current(&mut self.held()))
    }

    // --- 動作のログ ---

    pub fn write(&self, name: &str, level: Level, text: &str) {
        if level < Level::Info {
            return;
        }
        let line = |level: Level, text: &str| {
            format!("{} | {TOOL}.{name} | {} | pid={} | {text}\n", Local::now().format("%Y/%m/%d %H:%M:%S"), level.name(), std::process::id())
        };
        let mut t = self.held();
        let text = os_text(&line(level, text));
        if let Err(e) = self.put(&mut t, &text) {
            t.open = None;
            if self.fall_back(&mut t, why(&e)) {
                let told = format!("ログの保存先 {} に書けなくなったため、この PC のローカルに切り替えました: {}", t.requested, t.fallback);
                let _ = self.put(&mut t, &os_text(&line(Level::Warning, &told)));
                let _ = self.put(&mut t, &text);
            }
        }
    }

    fn put(&self, t: &mut Target, text: &str) -> io::Result<()> {
        let path = self.path_for(t, false);
        if t.open.as_ref().is_none_or(|(p, _)| *p != path) {
            t.open = Some((path.clone(), File::options().append(true).create(true).open(&path)?));
        }
        t.open.as_mut().map_or(Ok(()), |(_, f)| f.write_all(text.as_bytes()))
    }

    // --- 出来事 ---

    fn hint(&self, code: &str, app: &str) -> (String, Vec<String>) {
        let found = Some(&self.hints["Word"][code]).filter(|h| app == "Word" && h.is_array()).map(|h| (h, true));
        let (row, own) = found.unwrap_or((&self.hints["全体"][code], false));
        let meaning = row[0].as_str().unwrap_or("").to_string();
        let checks: Vec<String> = row[1].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect();
        match app {
            "Excel" | "Word" if !own => (meaning.replace("Excel・Word", app), checks.iter().map(|c| c.replace("Excel・Word", app)).collect()),
            "Excel・Word" => (meaning.replace("Excel を操作する", "Excel・Word を操作する"), checks),
            _ => (meaning, checks),
        }
    }

    /// 業務が渡してくる記録([`super::out::Out`])を書く。出来事なら、その番号
    pub fn take(&self, given: J) -> String {
        let text = |k: &str| text_or_empty(given.get(k));
        if given.get("event").is_some() {
            let fields = given["fields"].as_object().cloned().unwrap_or_default();
            return self.record(&text("event"), &text("result"), &text("ref"), &text("screen"), fields);
        }
        let level = [Level::Debug, Level::Info, Level::Warning, Level::Error].into_iter().find(|l| given["level"] == l.name()).unwrap_or(Level::Info);
        self.write(&text("log"), level, &text("text"));
        String::new()
    }

    pub fn record(&self, op: &str, result: &str, reference: &str, screen: &str, mut fields: Fields) -> String {
        let reference = if reference.is_empty() { fresh_ref() } else { reference.into() };
        let mut take = |k: &str| fields.shift_remove(k);
        let (code, message, detail) = (text_or_empty(take("code").as_ref()), text_or_empty(take("message").as_ref()), text_or_empty(take("detail").as_ref()));
        let (given, own) = (take("why").filter(|w| !w.is_null()), text_or_empty(take("screen").as_ref()));
        let mut entry = Entry::new();
        let mut put = |k: &str, v: J| drop(entry.insert(k.into(), v));
        put("ts", json!(Local::now().format("%Y-%m-%dT%H:%M:%S%.3f").to_string()));
        put("ref", json!(reference));
        put("pc", json!(self.pc));
        put("user", json!(self.user));
        put("ver", json!(self.version));
        put("pid", json!(std::process::id()));
        put("screen", json!(if own.is_empty() { screen.to_string() } else { own }));
        put("op", json!(op));
        put("result", json!(result));
        for (key, value) in [("code", &code), ("message", &message), ("detail", &detail)] {
            if !value.is_empty() {
                put(key, if key == "code" { json!(value) } else { clip(json!(value)) });
            }
        }
        let bad = matches!(result, "ng" | "refused");
        let (meaning, checks) = if code.is_empty() { Default::default() } else { self.hint(&code, &text_or_empty(fields.get("app"))) };
        let chain = match given {
            Some(J::Array(a)) => a.iter().map(|x| clip(json!(py_str(x)))).collect(),
            _ if bad => {
                let mut out: Vec<J> = vec![];
                for step in [message.clone(), if meaning.is_empty() { code.clone() } else { format!("{meaning}({code})") }, detail.clone()] {
                    let step = json!(strip(&step));
                    if step != "" && !out.contains(&step) {
                        out.push(clip(step));
                    }
                }
                out
            }
            _ => vec![],
        };
        if !chain.is_empty() {
            put("why", J::Array(chain));
        }
        if !checks.is_empty() && bad && !fields.contains_key("checks") {
            put("checks", json!(checks));
        }
        for (key, value) in fields {
            if !value.is_null() && value != "" {
                put(&key, clip(value));
            }
        }
        self.put_entry(&entry);
        let words: Vec<&str> = [op, result, &code].into_iter().filter(|t| !t.is_empty()).collect();
        let extra = entry.get("message").map_or_else(String::new, py_str) + &entry.get("detail").map_or_else(String::new, |d| format!(" / {}", py_str(d)));
        self.write("event", if result == "ng" { Level::Warning } else { Level::Info }, &format!("[ref={reference}] {} {extra}", words.join(" ")));
        reference
    }

    fn put_entry(&self, entry: &Entry) {
        let line = os_text(&(dumps(&J::Object(entry.clone())) + "\n"));
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..2 {
            let path = self.path_for(&mut self.held(), true);
            let wrote = File::options().append(true).create(true).open(&path).and_then(|mut f| f.write_all(line.as_bytes()));
            let Err(e) = wrote else { return };
            if !self.fall_back(&mut self.held(), strerror(&e)) {
                return;
            }
        }
    }

    // --- 読む・片付ける ---

    /// (道, 名前の中身)。いまの置き方 → 前の版の置き方
    fn files(&self, events: bool, own_only: bool) -> Vec<(PathBuf, Named)> {
        let now = self.current(&mut self.held());
        let bases: Vec<PathBuf> = if now == self.local { vec![now] } else { vec![now, self.local.clone()] };
        let me = self.owner();
        let (mut out, mut seen) = (vec![], BTreeSet::new());
        for (folder, base, legacy) in bases.iter().map(|b| (tool_dir(b), b, false)).chain(bases.iter().map(|b| (b.clone(), b, true))) {
            let mut names: Vec<String> = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            for name in names {
                let Some(info) = parse_name(&name, events, legacy) else { continue };
                let fits = match &info.owner {
                    None => *base == self.local,
                    Some(o) => *o == me || (*base != self.local && !own_only),
                };
                let path = folder.join(&name);
                if fits && path.is_file() && seen.insert(path.clone()) {
                    out.push((path, info));
                }
            }
        }
        out
    }

    /// 出来事を新しい順に。`reference` を渡すと、ほかの PC のぶんも含めて長く探す
    pub fn read(&self, days: i64, own_only: bool, reference: &str, limit: usize) -> Vec<Entry> {
        let named = !reference.is_empty();
        let since = Local::now().date_naive() - TimeDelta::days(if named { 400 } else { days });
        let mut paths: Vec<PathBuf> = self.files(true, own_only && !named).into_iter().filter(|(_, i)| i.day >= since).map(|(p, _)| p).collect();
        paths.sort();
        let mut rows: Vec<Entry> = vec![];
        for path in paths {
            // 途中で読めない字があれば、そのファイルはそこまで
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let good = match std::str::from_utf8(&bytes) {
                Ok(t) => t,
                Err(e) => std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or(""),
            };
            for line in good.lines().filter(|l| !named || l.contains(reference)) {
                let Ok(J::Object(entry)) = loads(line) else { continue };
                if ["ts", "ref", "op"].iter().all(|k| entry.get(*k).is_some_and(J::is_string)) && (!named || entry["ref"] == reference) {
                    rows.push(entry);
                }
            }
        }
        rows.reverse();
        rows.sort_by(|a, b| b["ts"].as_str().cmp(&a["ts"].as_str()));
        rows.truncate(limit);
        rows
    }

    /// その出来事までの、同じ PC・同じ起動の動き(古い順)
    pub fn timeline(&self, entry: &Entry) -> Vec<Entry> {
        let ts = entry["ts"].as_str().unwrap_or("");
        let age = NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%S%.f").map_or(0, |t| (Local::now().date_naive() - t.date()).num_days());
        let mut rows: Vec<Entry> = self.read(age + 1, false, "", 5000).into_iter()
            .filter(|e| e.get("pc") == entry.get("pc") && e.get("pid") == entry.get("pid") && e["ts"].as_str().unwrap_or("") <= ts).take(16).collect();
        rows.reverse();
        rows
    }

    pub fn status(&self) -> J {
        let mut t = self.held();
        let (file, events) = (self.path_for(&mut t, false), self.path_for(&mut t, true));
        let now = self.current(&mut t);
        let shown = |p: &Path| p.display().to_string();
        let local = shown(&tool_dir(&self.local));
        json!({"requested": t.requested, "dir": shown(&tool_dir(&now)), "local_dir": local, "visible_local_dir": local, "is_local": now == self.local,
               "fallback_reason": t.fallback, "keep_days": t.keep, "settings_error": t.settings_error, "owner": self.owner(),
               "file": shown(&file), "events_file": shown(&events)})
    }

    /// 設定に合わせて保存先・保存日数を替える
    pub fn apply(&self, requested: Option<&J>, days: Option<&J>) -> J {
        let before = self.log_dir().display().to_string();
        let wanted = normalize_dir(requested);
        let same = {
            let mut t = self.held();
            if let Some(days) = days.filter(|d| !d.is_null()) {
                t.keep = keep_days(Some(days));
            }
            wanted == t.requested && t.fallback.is_empty()
        };
        if same {
            return self.status();
        }
        let name = "logging";
        self.write(name, Level::Info, &format!("ログの保存先を替えます: {before} → {}", if wanted.is_empty() { "この PC のローカル(既定)" } else { &wanted }));
        self.resolve(&mut self.held(), wanted);
        self.write(name, Level::Info, &format!("ログの保存先: {} (前: {before})", self.log_dir().display()));
        let (requested, fallback) = { let t = self.held(); (t.requested.clone(), t.fallback.clone()) };
        if !fallback.is_empty() {
            self.write(name, Level::Warning, &format!("ログの保存先 {requested} に書けないため、この PC のローカルに残します: {fallback}"));
        }
        self.status()
    }

    /// 保存日数を過ぎた自分のぶんを消す。**設定を読めないときは消さない**(日数が分からない)
    pub fn prune(&self) -> usize {
        self.log_dir();
        if !self.held().settings_error.is_empty() {
            match self.read_settings() {
                Err(why) => {
                    self.held().settings_error = why.clone();
                    self.write("logging", Level::Warning, &format!("設定ファイルを読めないため、古いログを消しません(保存日数が分からない): {why}"));
                    return 0;
                }
                Ok(settings) => {
                    let mut t = self.held();
                    t.keep = keep_days(settings.get(KEY_KEEP));
                    t.settings_error.clear();
                }
            }
        }
        let limit = Local::now().date_naive() - TimeDelta::days(self.held().keep);
        [false, true].into_iter().flat_map(|events| self.files(events, true)).filter(|(p, i)| i.day < limit && std::fs::remove_file(p).is_ok()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書けない場所を決めてもこの_pc_に残し_直ったら戻る() {
        let base = std::env::temp_dir().join(format!("alltools_diary_{}", std::process::id()));
        let (local, shared) = (base.join("logs"), base.join("共有"));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&shared, "フォルダではない").unwrap();
        let settings = base.join("user_settings.json");
        std::fs::write(&settings, json!({"log_dir": shared, "log_keep_days": 8}).to_string()).unwrap();
        let d = Diary::new(local.clone(), settings.clone(), "1.0.0");
        d.record("x", "ng", "0101-0000-AAAA", "s", Entry::from_iter([("code".to_string(), json!("bad_token"))]));
        let s = d.status();
        assert_eq!((s["is_local"].clone(), s["keep_days"].clone()), (json!(true), json!(8)));
        assert!(!s["fallback_reason"].as_str().unwrap().is_empty());
        assert_eq!(d.read(7, false, "", 10)[0]["ref"], "0101-0000-AAAA");
        // 直ったら、次の試し直しでそちらへ。手元に残したぶんも続けて読める
        std::fs::remove_file(&shared).unwrap();
        d.held().retry_at = Some(Instant::now());
        d.record("y", "ok", "0101-0000-BBBB", "s", Entry::new());
        assert_eq!(d.status()["is_local"], false);
        assert_eq!(d.read(7, false, "", 10).len(), 2);
        // 自分の古いぶんだけ消す。設定を読めなければ消さない
        let mine = shared.join(TOOL).join(format!("inspection_20200101_{}.log", d.owner()));
        let other = shared.join(TOOL).join("inspection_20200101_other_pc.log");
        std::fs::write(&mine, "").unwrap();
        std::fs::write(&other, "").unwrap();
        d.held().settings_error = "読めない".into();
        std::fs::write(&settings, "{").unwrap();
        assert_eq!(d.prune(), 0);
        std::fs::write(&settings, "{}").unwrap();
        assert_eq!(d.prune(), 1);
        assert!(!mine.exists() && other.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
