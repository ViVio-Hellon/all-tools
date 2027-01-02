//! 管理者以外停止(元: `remote_stop.py`。入口と4ツールで同じ物)。
//!
//! 管理者が共有に「止めてほしい」というお願いを置くと、ほかの PC は、保存していない入力と実行中の処理が
//! 無くなってから自分で止まる。5分たっても片付かなければ、控えを書いてから強制で止める。
//!
//! - **読めない ≠ お願いが無い。** 読めないときは、前の判断のまま続ける
//! - 中のツールは、自分では止まらない。「止めてよい」と手元に書き、入口がまとめて閉じる

mod request;
mod watch;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use serde_json::{json, Map, Value as J};

use crate::log;
use crate::pyjson::{dumps_indent, py_str, text_or_empty};
use crate::pyjson_read::{decode, loads, without_bom};
use crate::pynum::{is_space, py_float, strip};
use crate::pyos::{self, error_text, make_dirs, with_suffix};
use crate::pypath::{confirmed_missing, normcase};

pub use request::{Overview, Refused};
pub use watch::{Hooks, State, Watcher, KEEP_FAILED};

pub const FOLDER: &str = "日報複合ツール_管理者以外停止";
pub const REQUEST_NAME: &str = "お願い.json";
const PRESENCE_DIR: &str = "稼働中";
const LOCAL_DIR: &str = "管理者以外停止";
const KEEP_DIR: &str = "停止控え";
const DONE_DIR: &str = "戻した";
const MEMORY_NAME: &str = "管理者以外停止_最後に見たお願い.json";
const SPARED_NAME: &str = "管理者以外停止_止めないお願い.json";
const DISTRIBUTION_FILES: [&str; 2] = ["日報複合ツール.json", "統合ツール.json"];
const SCREEN_REPORT_SEC: f64 = 90.0;
pub(crate) const MEMORY_KEEP_SEC: f64 = 6.0 * 3600.0;

/// 環境変数の読み方(exe は、ツールごとに渡すはずだった値を重ねて見せる)
pub type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Place = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

/// 待つ長さ(秒)。試験は `ALLTOOLS_REMOTE_STOP_TIMES` で短くする
#[derive(Debug, Clone)]
pub struct Times {
    pub grace: f64,
    pub notice: f64,
    pub poll: f64,
    pub beat: f64,
    pub stale: f64,
    pub block: f64,
    pub flush: f64,
    pub host_extra: f64,
    pub orphan: f64,
    pub local_stale: f64,
    pub call_limit: f64,
    pub hard_exit: f64,
    pub writing: f64,
    pub settle: f64,
    pub read_again: Vec<f64>,
}

impl Times {
    pub fn read(text: &str) -> Self {
        let mut t = Self {
            grace: 300.0, notice: 30.0, poll: 5.0, beat: 60.0, stale: 180.0, block: 60.0, flush: 10.0, host_extra: 20.0,
            orphan: 90.0, local_stale: 20.0, call_limit: 15.0, hard_exit: 60.0, writing: 300.0, settle: 1.0,
            read_again: vec![0.2, 0.5, 1.0],
        };
        for part in text.split(',') {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let Some(value) = py_float(value) else { continue };
            *match strip(key) {
                "grace" => &mut t.grace,
                "notice" => &mut t.notice,
                "poll" => &mut t.poll,
                "beat" => &mut t.beat,
                "stale" => &mut t.stale,
                "block" => &mut t.block,
                "flush" => &mut t.flush,
                "host_extra" => &mut t.host_extra,
                "orphan" => &mut t.orphan,
                "local_stale" => &mut t.local_stale,
                "call_limit" => &mut t.call_limit,
                "hard_exit" => &mut t.hard_exit,
                "writing" => &mut t.writing,
                "settle" => &mut t.settle,
                _ => continue,
            } = value;
        }
        t
    }
}

/// 時計。`wall` は壁の時計(ほかの PC と見比べる)、`awake` は戻らない時計(待つ長さ)
#[derive(Clone)]
pub struct Clock {
    pub wall: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub awake: Arc<dyn Fn() -> f64 + Send + Sync>,
}

/// お願いに付ける、毎回ちがう番号
pub(crate) fn fresh() -> String {
    use sha2::Digest;
    sha2::Sha256::digest(pyos::unique().as_bytes())[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl Default for Clock {
    fn default() -> Self {
        let from = Instant::now();
        Self {
            wall: Arc::new(|| SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())),
            awake: Arc::new(move || from.elapsed().as_secs_f64()),
        }
    }
}

pub struct Setup {
    pub app: String,
    pub app_id: String,
    pub version: String,
    /// このツールの手元の領域(最後に見たお願い・控えを置く)
    pub local_root: Option<PathBuf>,
    /// 一式のフォルダ
    pub bundle: Option<PathBuf>,
    /// 日報複合ツールの中のツール(自分では止まらない)
    pub hosted: bool,
    /// どこにも決めていないときの共有のフォルダ
    pub default_shared: String,
    /// お願いを置く共有の決め方(入口だけが自分で決める)
    pub root: Option<Place>,
    /// 記録の名前
    pub log: &'static str,
    pub env: Env,
    pub pid: u32,
}

pub struct Desk {
    pub setup: Setup,
    pub times: Times,
    pub clock: Clock,
    /// お願いの番号の作り方
    pub fresh: Arc<dyn Fn() -> String + Send + Sync>,
    notes: Mutex<Vec<String>>,
    screens: Mutex<Vec<(String, f64, Vec<String>)>>,
    watcher: Mutex<Option<Arc<Watcher>>>,
}

pub(crate) fn fold(v: &J) -> String {
    crate::pystr::fold(&text_or_empty(v))
}

pub fn same_pc(a: &J, b: &J) -> bool {
    !fold(a).is_empty() && fold(a) == fold(b)
}

/// `float(値)`。読めない・数でないなら `other`
pub(crate) fn number(v: Option<&J>, other: f64) -> f64 {
    let n = match v {
        Some(J::Bool(b)) => Some(f64::from(u8::from(*b))),
        Some(J::Number(n)) => n.as_f64(),
        Some(J::String(s)) => py_float(s),
        _ => None,
    };
    n.filter(|n| n.is_finite()).unwrap_or(other)
}

pub(crate) fn span(sec: f64) -> String {
    if sec >= 60.0 && sec % 60.0 == 0.0 { format!("{}分", (sec / 60.0) as i64) } else { format!("{}秒", sec as i64) }
}

/// ファイルの名前に使える字にする
fn safe(text: &str) -> String {
    let (mut out, mut before) = (String::new(), false);
    for c in text.chars() {
        let bad = is_space(c) || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if !bad {
            out.push(c);
        } else if !before {
            out.push('_');
        }
        before = bad;
    }
    if out.is_empty() { "不明".into() } else { out }
}

pub(crate) fn clock_text(at: f64, form: &str) -> Option<String> {
    let at = DateTime::from_timestamp(at.floor() as i64, 0).filter(|_| at.abs() < 2.5e11)?;
    Some(at.with_timezone(&Local).format(form).to_string())
}

/// 無ければ `None`。読めなければ理由(読めない ≠ 無い)
fn read_once(path: &Path) -> Result<Option<Map<String, J>>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return if confirmed_missing(path) { Ok(None) } else { Err(format!("{} に届きません", path.display())) };
        }
        Err(e) => return Err(crate::pyos::open_text(&e, path)),
    };
    match loads(without_bom(decode(&bytes)?))? {
        J::Object(o) => Ok(Some(o)),
        _ => Err("中身が JSON のまとまりではありません".into()),
    }
}

fn read_plain(path: &Path) -> Option<Map<String, J>> {
    read_once(path).ok().flatten()
}

/// `*.json` の名前の順
fn json_files(dir: &Path, head: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path())
        .filter(|p| { let n = pyos::file_name(p); n.starts_with(head) && n.ends_with(".json") }).collect();
    out.sort_by_key(|p| normcase(&pyos::file_name(p)));
    out
}

pub(crate) fn texts(v: Option<&J>) -> Vec<String> {
    v.and_then(J::as_array).map(|a| a.iter().map(py_str).collect()).unwrap_or_default()
}

impl Desk {
    pub fn new(setup: Setup) -> Arc<Self> {
        let times = Times::read(&(setup.env)("ALLTOOLS_REMOTE_STOP_TIMES").unwrap_or_default());
        Self::with(setup, times, Clock::default(), Arc::new(fresh))
    }

    pub fn with(setup: Setup, times: Times, clock: Clock, fresh: Arc<dyn Fn() -> String + Send + Sync>) -> Arc<Self> {
        Arc::new(Self { setup, times, clock, fresh, notes: Mutex::default(), screens: Mutex::default(), watcher: Mutex::default() })
    }

    pub(crate) fn env(&self, name: &str) -> String {
        strip(&(self.setup.env)(name).unwrap_or_default()).into()
    }

    pub(crate) fn warn(&self, text: &str) {
        log::warn(self.setup.log, text);
    }

    pub(crate) fn info(&self, text: &str) {
        log::info(self.setup.log, text);
    }

    pub(crate) fn wall(&self) -> f64 {
        (self.clock.wall)()
    }

    // --- 置き場所 ---

    fn bundle(&self) -> Option<PathBuf> {
        self.setup.bundle.clone().or_else(|| Some(self.env("ALLTOOLS_ROOT")).filter(|t| !t.is_empty()).map(Into::into))
    }

    fn local_dir_name(&self) -> String {
        let app = self.bundle().and_then(|b| read_plain(&b.join("config").join("app.json")));
        let name = app.as_ref().map(|a| strip(&a.get("local_dir_name").map_or_else(String::new, text_or_empty)).to_string());
        name.filter(|n| !n.is_empty()).unwrap_or_else(|| "AllTools".into())
    }

    /// 日報複合ツールの手元の領域(5つで同じ所)
    pub fn alltools_local_root(&self) -> PathBuf {
        let custom = self.env("ALLTOOLS_LOCAL_DIR");
        if !custom.is_empty() {
            return custom.into();
        }
        let name = self.local_dir_name();
        for env in ["LOCALAPPDATA", "XDG_DATA_HOME"] {
            let base = self.env(env);
            if !base.is_empty() {
                return Path::new(&base).join(name);
            }
        }
        let home = ["USERPROFILE", "HOME"].iter().map(|n| self.env(n)).find(|t| !t.is_empty()).unwrap_or_default();
        Path::new(&home).join(".local").join("share").join(name)
    }

    fn integrated_setting(&self) -> Result<String, String> {
        let custom = self.env("ALLTOOLS_SETTINGS_PATH");
        let path = if custom.is_empty() { self.alltools_local_root().join("data").join("user_settings.json") } else { custom.into() };
        let shown = path.display();
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return if confirmed_missing(&path) { Ok(String::new()) } else { Err(format!("大設定の設定ファイルに届きません: {shown}")) };
            }
            Err(e) => return Err(format!("大設定の設定ファイルを読めません: {shown}: {}", crate::pyos::open_text(&e, &path))),
        };
        match decode(&bytes).and_then(|t| loads(without_bom(t))) {
            Ok(J::Object(o)) => Ok(strip(&o.get("shared_db_dir").map_or_else(String::new, text_or_empty)).into()),
            Ok(_) => Err(format!("大設定の設定ファイルの形が違います: {shown}")),
            Err(why) => Err(format!("大設定の設定ファイルが壊れています: {shown}: {why}")),
        }
    }

    fn distributed_setting(&self) -> String {
        let Some(base) = self.bundle() else { return String::new() };
        for name in DISTRIBUTION_FILES {
            let data = read_plain(&base.join("配布設定").join(name));
            if let Some(J::Object(settings)) = data.as_ref().and_then(|d| d.get("settings")) {
                return strip(&settings.get("shared_db_dir").map_or_else(String::new, text_or_empty)).into();
            }
        }
        String::new()
    }

    pub fn default_root(&self) -> Result<PathBuf, String> {
        let env = self.env("ALLTOOLS_REMOTE_STOP_DIR");
        if !env.is_empty() {
            return Ok(pyos::plain(&env));
        }
        let wanted = [self.integrated_setting()?, self.distributed_setting(), self.env("ALLTOOLS_SHARED_DB_DIR")];
        Ok(pyos::plain(&wanted.into_iter().find(|t| !t.is_empty()).unwrap_or_else(|| self.setup.default_shared.clone())))
    }

    pub fn shared_root(&self) -> Result<PathBuf, String> {
        self.setup.root.as_ref().map_or_else(|| self.default_root(), |f| f())
    }

    pub fn folder(&self) -> Result<PathBuf, String> {
        Ok(self.shared_root()?.join(FOLDER))
    }

    pub fn request_path(&self) -> Result<PathBuf, String> {
        Ok(self.folder()?.join(REQUEST_NAME))
    }

    pub fn presence_dir(&self) -> Result<PathBuf, String> {
        Ok(self.folder()?.join(PRESENCE_DIR))
    }

    pub fn local_status_dir(&self) -> PathBuf {
        self.alltools_local_root().join("runtime").join(LOCAL_DIR)
    }

    /// (PC 名, ログイン名)
    pub fn identity(&self) -> (String, String) {
        let first = |names: &[&str]| names.iter().map(|n| self.env(n)).find(|t| !t.is_empty());
        let login = first(&["ALLTOOLS_LOGIN_ID", "USERNAME", "LOGNAME", "USER", "LNAME"]).unwrap_or_default();
        let pc = first(&["ALLTOOLS_PC_NAME", "COMPUTERNAME"]).unwrap_or_else(pyos::host_name);
        (pc, login)
    }

    // --- 読み書き ---

    pub fn read_json(&self, path: &Path, retry: bool) -> Result<Option<Map<String, J>>, String> {
        let waits: &[f64] = if retry { &self.times.read_again } else { &[] };
        let mut last = read_once(path);
        for wait in waits {
            if last.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_secs_f64(*wait));
            last = read_once(path);
        }
        last.map_err(|why| format!("{}: {why}", path.display()))
    }

    pub fn write_json(&self, path: &Path, data: &J, warn: bool) -> bool {
        let temp = with_suffix(path, &format!(".{}.tmp", self.setup.pid));
        let wrote = make_dirs(path.parent().unwrap_or(path))
            .and_then(|_| std::fs::write(&temp, pyos::os_text(&dumps_indent(data, 2))).map_err(|e| crate::pyos::open_text(&e, &temp)))
            .and_then(|_| std::fs::rename(&temp, path).map_err(|e| format!("{} -> '{}'", error_text(&e, &temp), path.display())));
        let Err(why) = wrote else { return true };
        let _ = std::fs::remove_file(&temp);
        let text = format!("管理者以外停止のファイルを書けませんでした({}): {why}", path.display());
        if warn { self.warn(&text) } else { log::debug(self.setup.log, &text) }
        false
    }

    // --- 前の回に強制で止めたときの控え ---

    pub fn keep_dir(&self) -> Option<PathBuf> {
        self.setup.local_root.as_ref().map(|b| b.join("data").join(KEEP_DIR))
    }

    pub(crate) fn save_keep(&self, left: &[String], kept: &[String], request: Option<&J>) -> bool {
        if left.is_empty() && kept.is_empty() {
            return true;
        }
        let Some(base) = self.keep_dir() else { return false };
        let now = self.wall();
        let data = json!({"saved_at": now, "app": self.setup.app, "left": left, "kept": kept,
                          "request": request.map_or_else(String::new, request::describe)});
        let name = format!("keep-{}-{}.json", clock_text(now, "%Y%m%d-%H%M%S").unwrap_or_default(), self.setup.pid);
        let ok = self.write_json(&base.join(name), &data, true);
        if ok {
            let left = if left.is_empty() { "なし".into() } else { left.join("、") };
            self.warn(&format!("管理者以外停止: 強制で止める前に控えを書きました(残っていたもの: {left})"));
        }
        ok
    }

    /// 控えがあれば、画面に出す知らせにする(知らせたものは「戻した」へ移す)
    pub fn restore_keeps(&self) -> Vec<String> {
        let Some(base) = self.keep_dir() else { return vec![] };
        let mut notes = vec![];
        for path in json_files(&base, "keep-") {
            let data = match std::fs::read(&path).map_err(|e| crate::pyos::open_text(&e, &path)).and_then(|b| loads(decode(&b)?)) {
                Ok(J::Object(o)) => o,
                bad => {
                    let why = bad.err().unwrap_or_else(|| "形が違います".into());
                    self.warn(&format!("管理者以外停止の控えを読めないので知らせません(控えは残しています: {}): {why}", path.display()));
                    continue;
                }
            };
            let (left, kept) = (texts(data.get("left")), texts(data.get("kept")));
            let when = clock_text(number(data.get("saved_at"), 0.0), "%m/%d %H:%M").unwrap_or_default();
            let mut note = format!("{when} に管理者の停止(更新)で、{}を強制で止めました。", self.setup.app);
            if !left.is_empty() {
                note += &format!("そのとき残っていたもの: {}。", left.join("、"));
            }
            note += &kept.join(" ");
            notes.push(strip(&note).to_string());
            self.warn(&note);
            let done = base.join(DONE_DIR);
            let moved = make_dirs(&done).and_then(|_| std::fs::rename(&path, done.join(pyos::file_name(&path))).map_err(|e| error_text(&e, &path)));
            if let Err(why) = moved {
                self.warn(&format!("知らせた控えを移せませんでした(次の起動でもう一度知らせます): {why}"));
            }
        }
        notes
    }

    // --- 画面とのやり取り ---

    /// 画面が言い添えた「この画面で保存していない入力」
    pub fn screen_report(&self, page: &str, items: &J) {
        let page = crate::pystr::head(page, 80);
        if page.is_empty() {
            return;
        }
        let read = match items {
            J::String(s) => loads(s).unwrap_or_else(|_| json!([s])),
            other => other.clone(),
        };
        let names: Vec<String> = read.as_array().into_iter().flatten().map(|x| crate::pystr::head(strip(&py_str(x)), 200).to_string())
            .filter(|t| !t.is_empty()).take(20).collect();
        let now = (self.clock.awake)();
        let mut all = self.screens.lock().unwrap();
        match (all.iter().position(|(p, ..)| p == page), names.is_empty()) {
            (Some(i), true) => drop(all.remove(i)),
            (Some(i), false) => all[i] = (page.into(), now, names),
            (None, true) => {}
            (None, false) => all.push((page.into(), now, names)),
        }
    }

    pub fn screen_left(&self) -> Vec<String> {
        let now = (self.clock.awake)();
        let mut all = self.screens.lock().unwrap();
        all.retain(|(_, at, _)| now - at <= SCREEN_REPORT_SEC);
        let mut out = vec![];
        for name in all.iter().flat_map(|(.., names)| names) {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        out
    }

    /// 試験で「残っているもの」を外から足す
    pub(crate) fn test_left(&self) -> Vec<String> {
        let path = self.env("ALLTOOLS_REMOTE_STOP_TEST_LEFT");
        if path.is_empty() {
            return vec![];
        }
        pyos::read_text(Path::new(&path)).unwrap_or_default().lines().map(|l| strip(l).to_string()).filter(|l| !l.is_empty()).collect()
    }

    /// 入口が、中のツールより長く待つ秒数
    pub fn host_extra(&self) -> f64 {
        self.times.host_extra
    }

    pub fn user_note(&self, text: &str) {
        self.notes.lock().unwrap().push(text.into());
    }

    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.notes.lock().unwrap())
    }

    pub fn screen_state(&self) -> J {
        self.watcher().and_then(|w| w.screen_state()).unwrap_or(J::Null)
    }

    pub fn for_screen(&self, take: bool, page: &str, unsaved: Option<&J>) -> J {
        if let Some(unsaved) = unsaved.filter(|_| !page.is_empty()) {
            self.screen_report(page, unsaved);
        }
        let state = self.screen_state();
        json!({"state": state, "notes": if take { self.take_notes() } else { vec![] }})
    }

    /// `/api/health` に足すもの。帯の問い合わせ(`?remote_stop=1`)のときだけ一言を渡す
    pub fn from_query(&self, arg: impl Fn(&str) -> Option<String>) -> J {
        if self.watcher().is_none() && self.notes.lock().unwrap().is_empty() {
            return J::Null;
        }
        if arg("remote_stop").as_deref() != Some("1") {
            return self.for_screen(false, "", None);
        }
        self.for_screen(true, &arg("page").unwrap_or_default(), arg("unsaved").map(J::String).as_ref())
    }

    // --- 見張り ---

    pub fn watcher(&self) -> Option<Arc<Watcher>> {
        self.watcher.lock().unwrap().clone()
    }

    /// 見張りを差し替える(試験は、自分で時を進める)
    pub fn put_watcher(&self, w: Option<Arc<Watcher>>) {
        *self.watcher.lock().unwrap() = w;
    }

    /// 起動の入口。止めるなら理由
    pub fn gate(&self) -> Option<String> {
        self.startup_block()
    }

    /// 見張りを立てる(`restore` なら、前の回の控えを知らせにしてから)
    pub fn watch(self: &Arc<Self>, hooks: Hooks, restore: bool) -> Arc<Watcher> {
        if restore {
            self.restore_keeps().iter().for_each(|n| self.user_note(n));
        }
        let mut here = self.watcher.lock().unwrap();
        if let Some(w) = here.as_ref() {
            return w.clone();
        }
        let w = Watcher::new(self, hooks);
        w.start();
        here.insert(w).clone()
    }

    pub fn leave(&self) {
        let w = self.watcher.lock().unwrap().take();
        if let Some(w) = w {
            w.leave();
        }
    }

    /// 外から**強制で**止める前に: お願いを受けている途中なら控えを残す。残せなければその理由(残せたら空)
    pub fn keep_for_force(&self) -> String {
        self.watcher().map_or_else(String::new, |w| w.keep_for_force())
    }

    // --- 入口が、中のツールの答えを読む ---

    fn local_answers(&self) -> Vec<Map<String, J>> {
        let now = self.wall();
        let files: Vec<PathBuf> = std::fs::read_dir(self.local_status_dir()).into_iter().flatten().flatten().map(|f| f.path())
            .filter(|p| pyos::file_name(p).ends_with(".json")).collect();
        files.iter().filter_map(|p| read_plain(p)).filter(|d| now - number(d.get("beat_at"), 0.0) <= self.times.local_stale).collect()
    }

    fn hosted_answers(&self, id: &str) -> Vec<Map<String, J>> {
        self.local_answers().into_iter().filter(|d| d.get("request_id").and_then(J::as_str) == Some(id)).collect()
    }

    pub fn hosted_writing(&self, id: &str) -> Vec<String> {
        self.hosted_answers(id).iter().flat_map(|d| {
            let name = app_name(d);
            texts(d.get("writing")).into_iter().map(move |x| format!("{name}: {x}")).collect::<Vec<_>>()
        }).collect()
    }

    pub fn hosted_keep_failed(&self, id: &str) -> bool {
        self.hosted_answers(id).iter().any(|d| texts(d.get("left")).iter().any(|t| t == KEEP_FAILED))
    }

    /// (まだ待つか, 残っているもの)
    pub fn hosted_left(&self, id: &str) -> (bool, Vec<String>) {
        let (mut pending, mut items) = (false, vec![]);
        for data in self.local_answers() {
            let name = app_name(&data);
            if data.get("request_id").and_then(J::as_str) != Some(id) {
                pending = true;
                items.push(format!("{name}: 停止のお願いを確かめています"));
            } else if !data.get("ready").is_some_and(crate::pyjson::truthy) {
                pending = true;
                items.extend(texts(data.get("left")).iter().map(|x| format!("{name}: {x}")));
            }
        }
        (pending, items)
    }
}

fn app_name(d: &Map<String, J>) -> String {
    ["app", "app_id"].iter().filter_map(|k| d.get(*k)).map(text_or_empty).find(|t| !t.is_empty()).unwrap_or_else(|| "?".into())
}
