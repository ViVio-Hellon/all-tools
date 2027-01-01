//! 看板の記録を書く(元: `kanban/applog.py` と `kanban/trace.py` の書く側)。
//!
//! - ログ: `<置き場所>/kanban/<ライン>/kanban_DebugLog_<日時>_<PC名>.txt`。書けなければ一時フォルダ
//! - 記録: `<置き場所>/kanban/記録/<年月>/kanban_記録_<PC名>_<年月日>.jsonl`。警告以上・断った操作・通した操作を1件ずつ

use std::cell::Cell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Days, Local as Clock};
use serde_json::{json, Map, Value as J};

use super::trace::{parse_name, pc_tag, roots, Place, PREFIX};
use crate::http::Ask;
use crate::inspection::out::random_below;
use crate::log::{self, Level};
use crate::pyjson::{dumps, truthy};
use crate::pynum::{is_space, strip};
use crate::pyos::{file_name, os_text};
use crate::pystr::head;

pub const KEEP_DAYS: u64 = 365;
const TOOL: &str = "kanban";
const RULE: &str = "=========================================";
/// 記録に残さない入力(名前に含まれていたら伏せる)
const SECRETS: [&str; 5] = ["password", "パスワード", "token", "secret", "hash"];
const VALUE_MAX: usize = 300;
const ITEMS_MAX: usize = 40;
/// 裏の仕事の同じ警告を、続けて書かない間
const REPEAT: Duration = Duration::from_secs(600);

thread_local!(static BUSY: Cell<bool> = const { Cell::new(false) });

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 記録番号(`R-MMDD-HHMMSS-xxxx`)
pub fn new_ref(prefix: &str) -> String {
    format!("{prefix}-{}-{:04x}", Clock::now().format("%m%d-%H%M%S"), random_below(0x1_0000))
}

/// 入力を、記録に残せる形にする。合言葉は伏せ、長い値は切る
pub fn clean(v: &J) -> J {
    match v {
        J::Object(o) => J::Object(o.iter().take(ITEMS_MAX).map(|(k, v)| {
            let low = k.to_lowercase();
            let shown = match SECRETS.iter().any(|w| low.contains(w)) {
                true if v.is_null() || v == "" => "".into(),
                true => "(伏せました)".into(),
                false => clean(v),
            };
            (k.clone(), shown)
        }).collect()),
        J::Array(a) => a.iter().take(ITEMS_MAX).map(clean).collect(),
        J::String(s) => match s.chars().count() {
            n if n > VALUE_MAX => format!("{}…({n} 文字)", head(s, VALUE_MAX)).into(),
            _ => v.clone(),
        },
        v => v.clone(),
    }
}

/// 画面の要求(記録に添える)
pub fn request(ask: &Ask, number: &str) -> J {
    let args = clean(&args_of(ask));
    let body = if ["GET", "HEAD"].contains(&ask.method.as_str()) { J::Null } else { ask.json(false).map_or(J::Null, |b| clean(&b)) };
    json!({"ref": number, "method": ask.method, "path": ask.path, "args": if truthy(&args) { args } else { J::Null }, "body": body, "screen": head(ask.head("x-screen"), 12)})
}

/// 問い合わせの値(同じ名前は、はじめのもの)
pub fn args_of(ask: &Ask) -> J {
    let mut out = Map::new();
    for (k, v) in &ask.query {
        out.entry(k.clone()).or_insert_with(|| v.clone().into());
    }
    out.into()
}

/// 記録の1件
#[derive(Default)]
pub struct Entry<'a> {
    pub kind: &'a str,
    pub what: &'a str,
    pub level: Option<Level>,
    pub number: &'a str,
    pub place: &'a str,
    pub request: J,
    pub response: J,
    pub exception: J,
    pub extra: J,
}

/// 見えない字とファイル名に使えない字を落とす
fn sanitize(text: &str) -> String {
    strip(&text.chars().filter(|c| !(*c < ' ' || *c == '\u{7f}' || *c == '\u{3000}' || "\\/:*?\"<>|".contains(*c))).collect::<String>()).into()
}

fn log_name(now: DateTime<Clock>, pc: &str) -> String {
    let tag: String = sanitize(pc).chars().map(|c| if is_space(c) { '_' } else { c }).collect();
    format!("kanban_DebugLog_{}_{}.txt", now.format("%Y%m%d_%H%M%S"), if tag.is_empty() { "不明なPC" } else { &tag })
}

#[derive(Default)]
struct Target {
    /// 設定どおりの置き場所
    asked: String,
    line: String,
    file: Option<File>,
    path: Option<PathBuf>,
    /// 記録の置き場所
    records: Option<PathBuf>,
}

/// 記録に付ける、この端末の前提
#[derive(Default, Clone)]
struct Scene {
    mode: String,
    line: String,
}

type State = Arc<dyn Fn() -> J + Send + Sync>;
/// 同じ警告(場所・文)の、書いた時刻と、書かずに数えた数
type Repeats = HashMap<(String, String), (Instant, u32)>;

pub struct Diary {
    version: String,
    pc: String,
    login: String,
    target: Mutex<Target>,
    scene: Mutex<Scene>,
    state: Mutex<Option<State>>,
    repeats: Mutex<Repeats>,
}

impl Diary {
    pub fn new(version: &str, pc: &str, login: &str) -> Arc<Self> {
        Arc::new(Self { version: version.into(), pc: pc.into(), login: login.into(), target: Mutex::default(), scene: Mutex::default(), state: Mutex::default(), repeats: Mutex::default() })
    }

    // ---------------------------------------------------------------- 置き場所
    /// 置き場所を開く。書けなければ、一時フォルダへ
    pub fn open(&self, folder: &str, line: &str) {
        let shown = Some(sanitize(line)).filter(|l| !l.is_empty()).unwrap_or_else(|| "Unknown".into());
        let name = log_name(Clock::now(), &self.pc);
        let mut t = Target { asked: folder.into(), line: line.into(), ..Target::default() };
        for base in [PathBuf::from(folder), std::env::temp_dir()] {
            let dir = base.join(TOOL).join(&shown);
            let path = dir.join(&name);
            let opened = std::fs::create_dir_all(&dir).and_then(|()| File::options().create(true).append(true).open(&path));
            if let Ok(file) = opened {
                (t.file, t.path, t.records) = (Some(file), Some(path), Some(base.join(TOOL).join("記録")));
                break;
            }
        }
        let path = t.path.clone();
        {
            let mut now = held(&self.target);
            if t.records.is_none() {
                t.records = now.records.take(); // どこにも書けない。前の場所のまま
            }
            *now = t;
        }
        if let Some(path) = path {
            for text in [RULE.into(), "デバッグログ開始".into(), format!("バージョン: {}", self.version), format!("ライン名: {shown}"), format!("PC名: {}", self.pc), format!("ログファイル: {}", path.display()), RULE.into()] {
                self.plain(&text);
            }
        }
    }
    /// 置き場所を変えて開き直す
    pub fn reopen(&self, folder: &str) {
        let (old, line) = {
            let t = held(&self.target);
            (t.path.clone(), t.line.clone())
        };
        if old.is_some() {
            self.plain(&format!("ログの置き場所を変えます: {folder}"));
        }
        self.open(folder, &line);
        if let Some(old) = old {
            self.plain(&format!("前のログ: {}", old.display()));
        }
    }
    pub fn close(&self) {
        for text in [RULE, "デバッグログ終了", RULE] {
            self.plain(text);
        }
        *held(&self.target) = Target::default();
    }
    /// いまのログのファイル
    pub fn path(&self) -> String {
        held(&self.target).path.as_ref().map_or_else(String::new, |p| p.display().to_string())
    }
    /// 設定どおりの置き場所(逃げた先ではない)
    pub fn asked(&self) -> String {
        held(&self.target).asked.clone()
    }
    /// 記録を書いている場所
    pub fn records(&self) -> Option<PathBuf> {
        held(&self.target).records.clone()
    }
    /// 起動できないときに案内するフォルダ
    pub fn folder(&self) -> String {
        held(&self.target).path.as_ref().and_then(|p| p.parent()).map_or_else(String::new, |p| p.display().to_string())
    }

    pub fn set_scene(&self, mode: &str, line: &str) {
        *held(&self.scene) = Scene { mode: mode.into(), line: line.into() };
    }
    /// エラーのときに添える「その時の状態」
    pub fn set_state(&self, state: impl Fn() -> J + Send + Sync + 'static) {
        *held(&self.state) = Some(Arc::new(state));
    }

    // ---------------------------------------------------------------- 書く
    fn line(&self, name: &str, level: Level, number: &str, text: &str) {
        let tail = if number.is_empty() { String::new() } else { format!("  [記録 {number}]") };
        let line = format!("{} | {:<7} | {name} | {text}{tail}\n", Clock::now().format("%Y/%m/%d %H:%M:%S"), level.name());
        if let Some(file) = held(&self.target).file.as_mut() {
            let _ = file.write_all(os_text(&line).as_bytes());
        }
    }
    fn plain(&self, text: &str) {
        self.line(TOOL, Level::Info, "", text);
    }

    /// 1行書く。警告以上は、記録にも残す
    pub fn put(&self, name: &str, level: Level, request: Option<&J>, text: &str) {
        let name = &if name.starts_with(TOOL) || name.starts_with("dbkit") { name.to_string() } else { format!("{TOOL}.{name}") };
        if level < Level::Warning {
            return self.line(name, level, "", text);
        }
        let error = level == Level::Error;
        let asked = request.and_then(|r| r["ref"].as_str()).filter(|t| !t.is_empty()).map(String::from);
        let number = asked.unwrap_or_else(|| new_ref(if error { "E" } else { "W" }));
        self.line(name, level, &number, text);
        let mut extra = json!({"thread": std::thread::current().name().unwrap_or("exe")});
        if !error && request.is_none() {
            let key = (name.clone(), head(text, VALUE_MAX).to_string());
            let (mut all, now) = (held(&self.repeats), Instant::now());
            match all.get_mut(&key) {
                Some((at, n)) if now.duration_since(*at) < REPEAT => {
                    *n += 1;
                    return;
                }
                Some((_, n)) if *n > 0 => extra["前の記録からの同じ警告"] = format!("{n} 回(書かずに数えた)").into(),
                _ => {}
            }
            all.insert(key, (now, 0));
            if all.len() > 500 {
                all.clear();
            }
        }
        self.record(Entry {
            kind: if error { "error" } else { "warning" }, what: head(text, 2000), level: Some(level), number: &number, place: name, request: request.cloned().unwrap_or_default(), extra, ..Entry::default()
        });
    }

    /// 記録を1件書いて、番号を返す。書けなくても、何も言わない
    pub fn record(&self, e: Entry) -> String {
        let level = e.level.unwrap_or(Level::Info);
        let number = if e.number.is_empty() { new_ref(match level { Level::Error => "E", Level::Warning => "W", _ => "I" }) } else { e.number.into() };
        if BUSY.replace(true) {
            return number;
        }
        let _ = self.write(&e, level, &number);
        BUSY.set(false);
        number
    }
    fn write(&self, e: &Entry, level: Level, number: &str) -> io::Result<()> {
        let (now, scene) = (Clock::now(), held(&self.scene).clone());
        let mut out = json!({
            "ref": number, "at": now.format("%Y/%m/%d %H:%M:%S%.3f").to_string(), "level": level.name(), "kind": e.kind, "where": e.place, "what": e.what,
            "pc": self.pc, "login": self.login, "mode": scene.mode, "line": scene.line, "version": self.version, "pid": std::process::id()});
        let state = held(&self.state).clone().filter(|_| level >= Level::Warning).map_or(J::Null, |f| f());
        for (key, value) in [("request", &e.request), ("response", &e.response), ("exception", &e.exception), ("state", &state), ("extra", &e.extra)] {
            if truthy(value) {
                out[key] = value.clone();
            }
        }
        let Some(root) = self.records() else { return Ok(()) };
        let dir = root.join(now.format("%Y%m").to_string());
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{PREFIX}{}_{}.jsonl", pc_tag(&self.pc), now.format("%Y%m%d")));
        // 1回で書き切る(共有フォルダに置いても、行が混ざらず、開きっぱなしで掴まない)
        File::options().create(true).append(true).open(path)?.write_all(os_text(&(dumps(&out) + "\n")).as_bytes())
    }

    /// この仕事のあいだの記録の書き先
    pub fn sink(self: &Arc<Self>, request: Option<J>) -> log::Local {
        let me = self.clone();
        Arc::new(move |name, level, text| me.put(name, level, request.as_ref(), text))
    }

    // ---------------------------------------------------------------- 片付け
    /// この端末の、古い記録を消す。消した数
    pub fn prune(&self) -> usize {
        let (Some(root), Some(edge)) = (self.records(), Clock::now().date_naive().checked_sub_days(Days::new(KEEP_DAYS))) else { return 0 };
        let (mine, mut gone) = (pc_tag(&self.pc), 0);
        for (base, _, prefix) in roots(&Place { shown: root.clone(), read: root }) {
            for month in folders(&base) {
                let files: Vec<PathBuf> = std::fs::read_dir(&month).into_iter().flatten().flatten().map(|f| f.path()).collect();
                for path in files {
                    let old = parse_name(&file_name(&path), prefix).is_some_and(|(pc, day)| pc == mine && day < edge);
                    gone += usize::from(old && std::fs::remove_file(&path).is_ok());
                }
                let _ = std::fs::remove_dir(&month); // 空になったものだけ消える
            }
        }
        gone
    }
}

/// 年月のフォルダ
fn folders(base: &Path) -> Vec<PathBuf> {
    let month = |p: &PathBuf| file_name(p).len() == 6 && file_name(p).bytes().all(|b| b.is_ascii_digit());
    std::fs::read_dir(base).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.is_dir() && month(p)).collect()
}
