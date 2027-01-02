//! カレンダーを、exe の中だけで動かす(Python を起こさない)。元: `start_app.py` `boot_server.py` `app/__init__.py` `app/tracing.py` `app/shell.py` `app/routes/*`

use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use chrono::{Datelike, Local as Clock};
use serde_json::{json, Map, Value as J};

use super::diary::{new_id, new_ref, Diary, KEEP_DAYS, MARKS};
use super::local::LINE;
use super::screen::{Lock, OTHER};
use super::sources::{text, Places};
use super::{panel, print, report, Boot, Business, Facts};
use crate::app_conf::AppConf;
use crate::boot_page::BootPage;
use crate::connection::{is_broken_db_error, set_aside_broken};
use crate::http::{self, same, Answer, Ask};
use crate::log::{self, Level};
use crate::native::{env, kit, Failure, Inside, Said, Setup};
use crate::pyjson::{dumps, py_str, text_or_empty, truthy};
use crate::pynum::{py_int, strip};
use crate::pystr::head;
use crate::remote_stop::{self, Desk, Hooks};
use crate::save_out::{self, SaveOut};
use crate::sqlite_toolkit::error_text;
use crate::templates::Pages;
use crate::ui_memory::{self, Memory};
use crate::{home, pyos};

const LAUNCHER: &str = "launcher";
const REQUEST: &str = "app.request";
const HEALTH: &str = "app.routes.health";
const STEPS: [(&str, &str); 4] = [("env", "実行環境"), ("prepare", "準備"), ("sync", "同期"), ("done", "完了")];
const HOSTS: [&str; 5] = ["127.0.0.1", "localhost", "[::1]", "::1", "app.localhost"];
/// いま使ってよい画面でなくても通す、書く要求
const ANY_SCREEN: [&str; 5] = ["/api/screen/claim", "/api/alive", "/api/ui-memory", "/api/shutdown", "/api/client-log"];
/// 短い間隔で何度も来るもの(操作の記録に残さない)
const QUIET: [&str; 4] = ["/api/alive", "/api/health", "/api/sync", "/api/client-log"];
const SECRETS: [&str; 4] = ["password", "pass", "パスワード", "token"];
const SECRET_KEYS: [&str; 3] = ["current", "new", "confirm"];
const BODY_LIMIT: usize = 400;
const SLOW: Duration = Duration::from_millis(3000);
const REPEAT: Duration = Duration::from_secs(60);
const HEARTBEAT_MS: i64 = 20_000;
const SHUTDOWN_DELAY: Duration = Duration::from_millis(400);
/// 終わる前に未送信を送る上限(画面の「終了」・窓を閉じた)
const EXIT_SEND: Duration = Duration::from_secs(8);
const CLOSE_SEND: Duration = Duration::from_secs(5);
/// 前の回の同期が終わるのを待つ上限・起動の途中に来た要求を待たせる上限
const LAST_SYNC: Duration = Duration::from_secs(20);
const START_LIMIT: Duration = Duration::from_secs(120);
const MAX_BODY: usize = 64 * 1024 * 1024;
const CLIENT_PER_MIN: usize = 30;
const CLIENT_REPEAT: Duration = Duration::from_secs(600);
const FAVICON: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" rx=\"6\" fill=\"#2f5d8a\"/>\
    <rect x=\"6\" y=\"9\" width=\"20\" height=\"16\" rx=\"2\" fill=\"#ffffff\"/><rect x=\"6\" y=\"9\" width=\"20\" height=\"4\" rx=\"2\" fill=\"#d24b45\"/>\
    <rect x=\"9\" y=\"16\" width=\"4\" height=\"4\" fill=\"#2f5d8a\"/></svg>";

/// 前の回の業務。開き直したとき、同期が残っていれば終わるのを待つ(同じ手元DB を2つで使わない)
static LAST: Mutex<Option<Arc<Business>>> = Mutex::new(None);

/// 同じ断り(状態・呼び方・道)の、始まりと省いた数
type Repeats = HashMap<(u16, String, String), (Instant, u32)>;

struct Stage {
    ready: bool,
    text: String,
    key: &'static str,
    error: String,
}

pub struct Calendar {
    setup: Setup,
    conf: AppConf,
    local: PathBuf,
    boot: Boot,
    diary: Arc<Diary>,
    remote: Arc<Desk>,
    memory: Memory,
    pages: Pages,
    save: SaveOut,
    screen: Lock,
    stage: Mutex<Stage>,
    business: OnceLock<Arc<Business>>,
    began: Instant,
    stopping: AtomicBool,
    /// 未送信を送り終えたか(2度送らない。2人目は1人目を待つ)
    flushed: Mutex<bool>,
    closed: Mutex<bool>,
    guard: Mutex<Option<kit::RuntimeLocks>>,
    me: Mutex<Weak<Calendar>>,
    /// 続いている断り: (始まり, 省いた数)
    repeats: Mutex<Repeats>,
    /// 画面から届いた不具合: 時刻と、文ごとの時刻
    told: Mutex<(VecDeque<Instant>, HashMap<String, Instant>)>,
}

/// 答え。`Err` は思わぬ失敗
type Done = Result<Answer, String>;

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn refuse(status: u16, code: &str, message: &str) -> Answer {
    Answer::json_ascii(status, &json!({"error": {"code": code, "message": message}}))
}

fn reads(ask: &Ask) -> bool {
    ["GET", "HEAD", "OPTIONS"].contains(&ask.method.as_str())
}

/// 業務の中身を返す道(合言葉が要る)
fn guarded(path: &str) -> bool {
    path.starts_with("/api/") || path.starts_with("/print")
}

/// `http://localhost:80/x` の `localhost:80`
fn netloc(url: &str) -> &str {
    url.split_once("//").map_or("", |(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
}

/// 起動の様子を答える口・終わる口(準備の途中でも待たせない)
fn free(path: &str) -> bool {
    matches!(path, "/" | "" | "/api/health" | "/api/alive" | "/api/shutdown") || path.starts_with("/static/")
}

fn masked(v: &J) -> J {
    match v {
        J::Object(o) => J::Object(o.iter().map(|(k, v)| {
            let low = k.to_lowercase();
            let secret = SECRET_KEYS.contains(&low.as_str()) || SECRETS.iter().any(|s| low.contains(s));
            (k.clone(), if secret && truthy(v) { "***".into() } else { masked(v) })
        }).collect()),
        J::Array(a) => a.iter().map(masked).collect(),
        v => v.clone(),
    }
}

/// 送られた中身を1行に。合言葉は伏せ、長いものは切る
fn summary(ask: &Ask) -> String {
    let mut parts = vec![];
    let mut query = Map::new();
    for (k, v) in ask.query.iter().filter(|(k, _)| k != "t") {
        query.entry(k.clone()).or_insert_with(|| v.clone().into());
    }
    if !query.is_empty() {
        parts.push(format!("query={}", dumps(&masked(&J::Object(query)))));
    }
    if !reads(ask) {
        if let Some(body) = ask.json(false).filter(|b| ![J::Null, json!({}), json!([])].contains(b)) {
            parts.push(format!("body={}", dumps(&masked(&body))));
        }
    }
    let text = parts.join(" ");
    match text.chars().count() {
        n if n > BODY_LIMIT => format!("{}…(残り{}字)", head(&text, BODY_LIMIT), n - BODY_LIMIT),
        _ => text,
    }
}

impl Calendar {
    fn gather(setup: &Setup) -> (AppConf, PathBuf, Boot) {
        let config = kit::from_env("CALENDAR_APP_CONFIG", setup.dir.join("config").join("app.json"));
        let conf = AppConf::load(&config, &json!({
            "app_id": "nlm.line-calendar", "display_name": "ライン管理カレンダー", "version": "0.0.0", "monitor_level": 1, "local_dir_name": "LineCalendar",
            "server": {"host": "127.0.0.1", "port": 8730, "port_retry": 3}, "monitoring": {"health_poll_seconds": 15, "sync_poll_ms": 1000}}));
        let local = home::local_root("CALENDAR_LOCAL_DIR", &conf.text("local_dir_name"));
        let boot = Self::boot(setup, &conf, &local, &config);
        (conf, local, boot)
    }

    /// 大設定の「まとめて書き出す」
    pub fn export_usual(setup: &Setup) -> Result<super::site::Written, super::admin::No> {
        super::site::export_usual(&super::local::Local::new(Self::gather(setup).2, Arc::new(super::local::Silent)))
    }

    pub fn new(setup: Setup) -> Arc<Self> {
        let (conf, local, boot) = Self::gather(&setup);
        let remote = Desk::new(remote_stop::Setup {
            app: "カレンダー".into(), app_id: "calendar".into(), version: conf.version(), local_root: Some(local.clone()),
            bundle: Some(setup.bundle.clone()), hosted: true, default_shared: setup.default_shared.clone(), root: None, log: LAUNCHER,
            env: env(&setup), pid: std::process::id(),
        });
        let mut pages = Pages::new(&setup.dir.join("app").join("templates"), "");
        pages.env().set_trim_blocks(true);
        pages.env().set_lstrip_blocks(true);
        Arc::new(Self {
            diary: Diary::new(boot.clone()),
            remote,
            memory: Memory::new(&local.join("data"), &["save_out.folder"], &["calendar.draft/"], "calendar.theme_default"),
            pages,
            save: SaveOut::default(),
            screen: Lock::default(),
            stage: Mutex::new(Stage { ready: false, text: "アプリを準備中".into(), key: "prepare", error: String::new() }),
            business: OnceLock::new(),
            began: Instant::now(),
            stopping: AtomicBool::new(false),
            flushed: Mutex::new(false),
            closed: Mutex::new(false),
            guard: Mutex::new(None),
            me: Mutex::new(Weak::new()),
            repeats: Mutex::default(),
            told: Mutex::default(),
            setup, conf, local, boot,
        })
    }

    fn boot(setup: &Setup, conf: &AppConf, local: &std::path::Path, config: &std::path::Path) -> Boot {
        let shown = |p: PathBuf| p.display().to_string();
        let named = |name: &str| std::env::var(name).ok().filter(|t| !t.is_empty());
        let data = kit::from_env("CALENDAR_HOME", local.join("data"));
        let own = setup.dir.join("配布設定");
        let dist = kit::from_env("CALENDAR_DISTRIBUTION_DIR", own.clone());
        let (node, user) = (pyos::host_name(), pyos::user_name());
        let given = named("CALENDAR_ADMIN_PASSWORD");
        let version_problem = kit::version_problem(&conf.version(), "3.0.0");
        Boot {
            places: Places {
                app_dir: setup.dir.clone(),
                home: std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default().into(),
                data_dir: named("CALENDAR_DATA_DB_DIR").map_or_else(String::new, |t| strip(&t).into()),
                master_dir: named("CALENDAR_MASTER_DB_DIR").map_or_else(String::new, |t| strip(&t).into()),
            },
            login: strip(&named("CALENDAR_LOGIN_ID").or_else(|| user.clone()).unwrap_or_default()).into(),
            pc: strip(&named("CALENDAR_PC_NAME").unwrap_or_else(|| if node.is_empty() { "(不明)".into() } else { node.clone() })).into(),
            operator: format!("{}@{}", user.unwrap_or_else(|| "unknown".into()), if node.is_empty() { "unknown" } else { &node }),
            version: conf.version_label(),
            facts: Facts {
                version: conf.version(), display_name: conf.text("display_name"),
                problems: [conf.load_error.clone(), version_problem].into_iter().filter(|t| !t.is_empty()).collect(),
                app_root: shown(setup.dir.clone()), data_home: shown(data.clone()), settings_file: shown(data.join("settings.json")),
                sqlite_file: shown(data.join("calendar.db")), backup: shown(local.join("backup")), logs: shown(local.join("logs")),
                local_root: shown(local.into()), config_file: shown(config.into()),
                dist_where: kit::integrated_where(&dist), dist_whole: kit::integrated_file(&setup.bundle, dist == own), dist,
                admin_given: given.is_some(), admin: given.unwrap_or_else(|| crate::admin_password::FIRST.into()),
            },
            homes: vec![data], backups: vec![local.join("backup")],
        }
    }

    fn info(&self, name: &str, text: &str) {
        self.diary.put(name, Level::Info, "-", "", text);
    }

    fn warn(&self, name: &str, text: &str) {
        self.diary.put(name, Level::Warning, "-", "", text);
    }

    fn mark(&self, text: &str, key: &'static str) {
        let mut s = held(&self.stage);
        (s.text, s.key) = (text.into(), key);
    }

    fn mark_error(&self, message: &str) {
        {
            let mut s = held(&self.stage);
            (s.error, s.text) = (message.into(), "起動に失敗しました".into());
        }
        self.diary.put("server", Level::Error, "-", "", &format!("起動エラー: {message}"));
    }

    // --- 起動 ---

    fn prepare(&self) -> Result<(), Failure> {
        kit::ensure_dirs(&self.local, &["runtime", "logs", "pycache", "cache", "work", "backup", "data"])?;
        self.diary.header(MARKS[0]);
        if !self.conf.load_error.is_empty() {
            self.warn(LAUNCHER, &format!("{} — 既定値で起動します", self.conf.load_error));
        }
        let guard = kit::runtime_locks(&home::all_roots("CALENDAR_LOCAL_DIR", &self.conf.text("local_dir_name"), &self.local), true).map_err(|browser| {
            if browser {
                self.warn(LAUNCHER, "ブラウザ版が動いているので、デスクトップ版は起動しません");
            }
            kit::already_running("ライン管理カレンダー", browser)
        })?;
        *held(&self.guard) = Some(guard);
        Ok(())
    }

    /// 手元DB を1度開く。壊れていたら脇へよけて、空で続ける(中身は取り込み元から取り込み直す)
    fn open_local(&self) -> Result<(), String> {
        let path = self.boot.homes[0].join("calendar.db");
        let Err(e) = super::store::connect(&path) else { return Ok(()) };
        let broken = error_text(&e);
        if !is_broken_db_error(&e) {
            return Err(broken);
        }
        let moved = set_aside_broken(&path).map_err(|e| format!(
            "作業用DBが壊れています({broken})。脇へよけることもできませんでした: {} ── ほかに開いているカレンダーの画面・プログラムを閉じてから、もう一度開いてください({})",
            path.display(), pyos::error_text(&e, &path)))?;
        self.warn(LAUNCHER, &format!("作業用DBが壊れていたので脇へよけ、空の作業用DBで始めます: {} → {}({broken})", path.display(), moved.display()));
        super::store::connect(&path).map(drop).map_err(|e| error_text(&e))
    }

    /// 待機画面を出したあとの準備
    fn build(self: &Arc<Self>) {
        self.info(LAUNCHER, &format!("待機画面まで {:.2}秒(デスクトップ版)", self.began.elapsed().as_secs_f64()));
        if let Some(why) = self.remote.gate() {
            return self.mark_error(&why); // 理由を出したまま待つ
        }
        self.watch();
        let last = held(&LAST).take();
        let end = Instant::now() + LAST_SYNC;
        while last.as_ref().is_some_and(|b| b.service.is_busy()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Err(why) = self.open_local() {
            return self.mark_error(&format!("初期化に失敗しました: {why}"));
        }
        let business = Arc::new(Business::with_host(self.boot.clone(), self.diary.clone(), false));
        if self.stopping.load(Ordering::SeqCst) {
            return; // 起動の途中で閉じた
        }
        *held(&LAST) = Some(business.clone());
        let _ = self.business.set(business.clone());
        self.mark("Accessと同期しています", "sync");
        business.local.logged("-", || business.begin());
        {
            let mut s = held(&self.stage);
            (s.ready, s.text, s.key) = (true, "起動完了".into(), "done");
        }
        self.info("server", "準備状態: ready=True stage=起動完了");
    }

    /// 管理者以外停止のお願いを見張る。初期化より先に立てる(失敗した PC も、お願いで止まるように)
    fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let business = {
            let me = me.clone();
            move || me.upgrade().and_then(|me| me.business.get().cloned())
        };
        let (left, keep, writing, screen) = (business.clone(), business.clone(), business, me.clone());
        let busy = |b: &Business| if b.service.is_busy() { vec!["取り込み元との同期".to_string()] } else { vec![] };
        let stop = Arc::new(move || if let Some(me) = me.upgrade() { me.stop() });
        let mut hooks = Hooks::new(stop, Arc::new(move || Some(left().map_or_else(Vec::new, |b| {
            let (mut items, count) = (busy(&b), b.service.unsent());
            if count > 0 {
                items.push(format!("取り込み元へまだ送っていない入力 {count} 件"));
            }
            items
        }))), "desktop");
        hooks.before_force = Some(Arc::new(move || {
            let mut kept = vec![];
            if keep().is_some_and(|b| b.service.unsent() > 0) {
                kept.push("まだ送っていない入力は手元(作業用DB)に残しています。次に起動したときに送ります。".to_string());
            }
            if screen.upgrade().is_some_and(|me| !me.remote.screen_left().is_empty()) {
                kept.push("画面で保存していなかった入力(設定の欄・マスタの行)は保存されていません。開き直して確かめてください\
                           (連絡の本文は、閉じていなければ画面に残っています)。".into());
            }
            Some(kept)
        }));
        hooks.writing = Some(Arc::new(move || Some(writing().map_or_else(Vec::new, |b| busy(&b)))));
        self.remote.watch(hooks, true);
    }

    /// 終わる前に、未送信を送れるだけ送る(1度だけ)
    fn flush(&self, limit: Duration) {
        let mut done = held(&self.flushed);
        if !std::mem::replace(&mut *done, true) {
            if let Some(b) = self.business.get() {
                b.local.logged("-", || b.leaving(limit));
            }
        }
    }

    /// 未送信を送り切ってから「終了してよい」を外枠へ(1度だけ)
    fn stop(&self) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            self.flush(EXIT_SEND);
            (self.setup.tell)(Said::Quit);
        }
    }

    // --- 要求に答える ---

    /// 通してよい要求か。だめなら断る答え
    fn refused(&self, ask: &Ask) -> Option<Answer> {
        let (host, path) = (ask.head("host"), ask.path.as_str());
        let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
        if !name.is_empty() && !HOSTS.contains(&name) {
            log::warn("app", &format!("知らない Host で要求が来ました: {}", crate::pyjson::py_repr(&json!(host))));
            return Some(refuse(403, "bad_host", "このアドレスからは利用できません。"));
        }
        if !guarded(path) || ["/api/health", "/api/alive"].contains(&path) {
            return None;
        }
        let given = Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).or(ask.arg("t")).unwrap_or("");
        if !same(given, &self.setup.token) {
            return Some(refuse(403, "bad_token", "この画面は無効になりました。アプリを開き直してください。"));
        }
        if reads(ask) {
            return None;
        }
        let origin = Some(ask.head("origin")).filter(|t| !t.is_empty()).unwrap_or(ask.head("referer"));
        if !origin.is_empty() && netloc(origin) != host {
            log::warn("app", &format!("別オリジンからの更新要求を断りました: {}", crate::pyjson::py_repr(&json!(origin))));
            return Some(refuse(403, "bad_origin", "別のページからは操作できません。"));
        }
        if !ANY_SCREEN.contains(&path) && !self.screen.allows(ask.head("x-screen-id"), Instant::now()) {
            log::warn("app", "使っていない画面からの更新要求を断りました");
            return Some(refuse(409, OTHER, "この画面は別の画面に切り替わっています。使う画面で操作してください。"));
        }
        None
    }

    /// 業務の用意ができるまで待つ。できなければ断る答え
    fn ready(&self) -> Result<&Arc<Business>, Answer> {
        let end = Instant::now() + START_LIMIT;
        loop {
            if let Some(b) = self.business.get() {
                return Ok(b);
            }
            if self.stopping.load(Ordering::SeqCst) || !held(&self.stage).error.is_empty() || Instant::now() >= end {
                return Err(refuse(503, "starting", "起動しています。しばらくお待ちください。"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn route(&self, ask: &Ask) -> Done {
        if let Some(no) = self.refused(ask) {
            return Ok(no);
        }
        let (path, get, post) = (ask.path.as_str(), ask.method == "GET", ask.method == "POST");
        let business = if free(path) {
            None
        } else {
            match self.ready() {
                Ok(b) => Some(b),
                Err(no) => return Ok(no),
            }
        };
        match path {
            ui_memory::PATH => {
                let (status, v) = ui_memory::respond(&self.memory, ask);
                return Ok(Answer::json_ascii(status, &v));
            }
            "/" | "" if get => return Ok(self.index()),
            "/api/health" if get => return Ok(Answer::json_ascii(200, &self.health(ask))),
            "/api/alive" if post => return Ok(self.alive(ask)),
            "/api/shutdown" if post => return Ok(self.shutdown(ask)),
            _ => {}
        }
        let Some(b) = business else { return Ok(http::not_found()) };
        let today = Clock::now().date_naive();
        match path {
            "/calendar" | "/history" | "/settings" if get => return self.page(b, &path[1..]),
            "/print" if get => return self.print(b, ask),
            "/api/screen/claim" if post => return Ok(self.claim(ask)),
            "/api/client-log" if post => return Ok(self.client_log(ask)),
            "/api/logs" if get => return Ok(Answer::json_ascii(200, &json!({
                "status": self.diary.status(), "errors": report::recent(&self.diary.folders(), 7, 50), "days": 7}))),
            "/api/logs/report" if get => return Ok(self.report(ask)),
            "/api/save-out" | "/api/save-out/folders" | "/api/save-out/open" if post => {
                // 既定の置き場所 `export` は、手元の領域の一覧に無い(Python の側も同じ所で落ちる。台帳に記録)
                let (status, v) = save_out::respond(&self.save, ask, &|| Err("未知のローカル領域: 'export' (使えるのは runtime, logs, pycache, cache, work, backup, data)".into()), "app")?;
                return Ok(Answer::json_ascii(status, &v));
            }
            _ => {}
        }
        if get {
            if let Some(done) = b.read(path, &ask.query, today) {
                return done.map(|(status, v)| Answer::json_ascii(status, &v));
            }
        } else if post {
            if let Some(done) = path.strip_prefix("/api/").and_then(|what| b.post(what, &ask.fields(), today)) {
                return done.map(|(status, v)| Answer::json_ascii(status, &v));
            }
        }
        let known = match path {
            "/calendar" | "/history" | "/settings" | "/print" | "/api/logs" | "/api/logs/report" => true,
            "/api/screen/claim" | "/api/client-log" | "/api/save-out" | "/api/save-out/folders" | "/api/save-out/open" => true,
            path => Business::reads(path) || path.strip_prefix("/api/").is_some_and(Business::writes),
        };
        Ok(if known { http::not_allowed() } else { http::not_found() })
    }

    fn index(&self) -> Answer {
        if held(&self.stage).ready {
            return http::redirect("/calendar");
        }
        Answer::html(BootPage {
            display_name: &self.conf.text("display_name"), version_label: &self.conf.version_label(), token: &self.setup.token, app_id: &self.conf.text("app_id"),
            poll_ms: self.conf.int("monitoring.sync_poll_ms"), home: "/calendar", log_dir: &self.diary.folder(), steps: &STEPS,
        }.render(&self.setup.dir))
    }

    /// 画面の器。業務の中身は載せない
    fn page(&self, b: &Business, name: &str) -> Done {
        let (conf, sync) = (b.local.conf(), b.service.to_json(Clock::now().date_naive()));
        let pending = sync["pending"].as_i64().unwrap_or(0);
        let (badge, kind) = match () {
            _ if sync["offline"] == true => ("!".to_string(), "alert"),
            _ if pending > 0 => (pending.to_string(), "wait"),
            _ => Default::default(),
        };
        let chosen = panel::theme(&conf);
        let item = |key: &str, label: &str, note: &str, badge: &str, kind: &str| json!({
            "key": key, "label": label, "url": format!("/{key}"), "note": note, "badge": badge, "badge_kind": kind});
        let values = json!({
            "display_name": self.conf.text("display_name"), "version_label": self.conf.version_label(), "token": self.setup.token, "version": self.conf.version(),
            "pid": std::process::id(), "my_line": Some(text(&conf, LINE)).filter(|t| !t.is_empty()).unwrap_or("未設定"), "active": name,
            "nav": [item("calendar", "カレンダー", "休み・連絡の登録と閲覧", "", ""), item("history", "履歴", "過去の月を見る(編集不可)", "", ""),
                    item("settings", "設定", "ライン設定・取り込み元との同期", &badge, kind)],
            "health_poll_ms": self.conf.int("monitoring.health_poll_seconds") * 1000, "sync_poll_ms": self.conf.int("monitoring.sync_poll_ms"),
            "heartbeat_ms": HEARTBEAT_MS, "favicon": FAVICON, "theme": chosen.unwrap_or("light"), "theme_chosen": chosen.is_some()});
        let tag = self.memory.tag(&self.setup.token, ui_memory::shell_theme(&self.setup.alltools_settings));
        self.pages.render(&format!("{name}.html"), &values, &[("ui_memory_tag", tag)]).map(Answer::html)
    }

    fn print(&self, b: &Business, ask: &Ask) -> Done {
        let now = Clock::now().naive_local();
        let given = |key: &str, default: i64| ask.arg(key).map_or(Some(default), py_int);
        let (Some(year), Some(month)) = (given("year", now.year().into()), given("month", now.month().into())) else {
            return Ok(refuse(400, "bad_request", "年月の指定が正しくありません。"));
        };
        let html = b.print(year, month, now)?;
        let (year, month) = print::clamp(year, month);
        log::info("app.routes.calendar", &format!("印刷用ページを返しました: {year}年{month}月"));
        // 文字の種類が2つ並ぶのは、これまでの応答のまま
        Ok(Answer::new(200, "text/html; charset=utf-8; charset=utf-8", html))
    }

    fn health(&self, ask: &Ask) -> J {
        let remote = self.remote.from_query(|name| ask.arg(name).map(String::from));
        let s = held(&self.stage);
        json!({
            "app_id": self.conf.text("app_id"), "display_name": self.conf.text("display_name"), "version": self.conf.version(),
            "app_root": self.boot.facts.app_root, "port": self.conf.int("server.port"), "pid": std::process::id(),
            "ready": s.ready, "stage": s.text, "stage_key": s.key, "startup_error": s.error,
            "uptime_sec": (self.began.elapsed().as_secs_f64() * 10.0).round() / 10.0, "remote_stop": remote})
    }

    /// 画面が生きていることの心拍・閉じた合図。いま使ってよい画面かも返す
    fn alive(&self, ask: &Ask) -> Answer {
        let origin = ask.head("origin");
        if !origin.is_empty() && origin != "null" && netloc(origin) != ask.head("host") {
            log::warn(HEALTH, &format!("別のサイトからの心拍を無視しました: {}", crate::pyjson::py_repr(&json!(origin))));
            return Answer::json_ascii(403, &json!({"ok": false, "error": {"code": "bad_origin", "message": "別のページからの心拍は受けません。"}}));
        }
        let body = ask.fields();
        let word = |k: &str| body.get(k).map_or_else(String::new, py_str);
        let (id, leaving) = (word("screen_id"), body.get("leaving").is_some_and(truthy));
        let active = if leaving && !id.is_empty() {
            self.screen.release(&id);
            true
        } else {
            self.screen.beat(&id, ["hidden", "frozen"].contains(&word("state").as_str()), Instant::now())
        };
        Answer::json_ascii(200, &json!({"ok": true, "watching": false, "active": active}))
    }

    fn claim(&self, ask: &Ask) -> Answer {
        let body = ask.fields();
        let done = self.screen.claim(&body.get("screen_id").map_or_else(String::new, py_str), body.get("force").is_some_and(truthy), Instant::now());
        let mut out = json!({"ok": done.ok, "message": done.message, "holder_since": done.since});
        if done.ok {
            return Answer::json_ascii(200, &out);
        }
        log::info("app.routes.screen", &format!("2枚目の画面を断りました (使用中: {} から)", done.since));
        out["error"] = json!({"code": done.reason, "message": done.message});
        Answer::json_ascii(409, &out)
    }

    fn shutdown(&self, ask: &Ask) -> Answer {
        let body = ask.fields();
        let yes = |k: &str| body.get(k).is_some_and(truthy);
        let (force, no) = (yes("force"), |reason: &str, running: J, message: &str| {
            Answer::json_ascii(409, &json!({"stopped": false, "reason": reason, "running": running, "message": message}))
        });
        if !force && self.business.get().is_some_and(|b| b.service.is_busy()) {
            return no("busy", json!(["取り込み元との同期"]), "取り込み元と同期しています。中断して終了しますか?");
        }
        if yes("check") {
            let failed = if force { self.remote.keep_for_force() } else { String::new() };
            if !failed.is_empty() {
                return no("keep_failed", json!([failed]), &failed);
            }
            return Answer::json_ascii(200, &json!({"stopped": false, "can_stop": true}));
        }
        log::info(HEALTH, &format!("停止要求を受け付けました (force={})", py_str(&force.into())));
        if let Some(me) = held(&self.me).upgrade() {
            std::thread::spawn(move || {
                std::thread::sleep(SHUTDOWN_DELAY);
                me.stop();
            });
        }
        Answer::json_ascii(200, &json!({"stopped": true, "message": "終了します"}))
    }

    fn report(&self, ask: &Ask) -> Answer {
        let reference = strip(ask.arg("ref").unwrap_or("")).to_uppercase();
        match report::report(&reference, &self.diary.folders()) {
            Some(text) => Answer::json_ascii(200, &json!({"ref": reference, "text": text})),
            None => refuse(404, "not_found", &format!("記録番号 {} の記録が見つかりません。番号を確かめてください(ログは{KEEP_DAYS}日で消えます)。",
                                                     if reference.is_empty() { "(空)" } else { &reference })),
        }
    }

    /// 画面で起きた不具合。1分に30件・同じ文は10分に1度
    fn client_log(&self, ask: &Ask) -> Answer {
        let body = ask.fields();
        let clip = |key: &str, limit: usize| {
            let text = body.get(key).map_or_else(String::new, text_or_empty).replace('\r', "");
            let cut = head(&text, limit);
            if cut.len() < text.len() { format!("{cut}…") } else { text }
        };
        let or = |text: String, other: &str| if text.is_empty() { other.to_string() } else { text };
        let message = or(clip("message", 500), "(文言なし)");
        {
            let (mut told, now) = (held(&self.told), Instant::now());
            while told.0.front().is_some_and(|at| now.duration_since(*at).as_secs_f64() > 60.0) {
                told.0.pop_front();
            }
            if told.0.len() >= CLIENT_PER_MIN || told.1.get(&message).is_some_and(|at| now.duration_since(*at) < CLIENT_REPEAT) {
                return Answer::json_ascii(200, &json!({"ok": false, "ref": ""}));
            }
            told.0.push_back(now);
            told.1.insert(message.clone(), now);
            if told.1.len() > 200 {
                told.1.retain(|_, at| now.duration_since(*at) < CLIENT_REPEAT);
            }
        }
        let at = |k: &str| body.get(k).map_or_else(String::new, py_str);
        let mut lines = vec![format!("  種類: {}", or(clip("kind", 40), "error")), format!("  画面: {}", or(clip("page", 300), "-"))];
        let source = clip("source", 300);
        if !source.is_empty() {
            lines.push(format!("  場所: {source}:{}:{}", at("line"), at("col")));
        }
        // 字下げして残す(1行目に見える形だと、別の記録の始まりと取り違える)
        lines.extend(clip("stack", 4000).lines().filter(|l| !strip(l).is_empty()).map(|l| format!("    {l}")));
        let reference = new_ref(Clock::now());
        self.diary.put("client", Level::Error, &trace(), &reference, &format!("画面でエラー: {message}\n{}", lines.join("\n")));
        Answer::json_ascii(200, &json!({"ok": true, "ref": reference}))
    }

    // --- 要求ごとの記録 ---

    /// 処理が終わらなかった。設定を読めないだけなら、思わぬエラーと分ける(書く処理はその手前で止まっている)
    fn failed(&self, ask: &Ask, why: &str) -> Answer {
        match self.business.get().map(|b| b.local.conf_checked()) {
            Some(Err(unread)) => {
                log::warn(REQUEST, &format!("読めないため断りました {} {}: {unread}", ask.method, ask.path));
                refuse(503, "unreadable", &format!("この端末の設定ファイルを読めませんでした。何も書き換えていません。少しして、もう一度やってください。({unread})"))
            }
            _ => self.unexpected(ask, why),
        }
    }

    /// 思わぬエラー。記録番号を付けて残し、画面にも同じ番号を返す
    fn unexpected(&self, ask: &Ask, why: &str) -> Answer {
        let reference = new_ref(Clock::now());
        let given = summary(ask);
        self.diary.put(REQUEST, Level::Error, &trace(), &reference, &format!("思わぬエラー {} {}: {why}\n  入力: {}", ask.method, ask.path, if given.is_empty() { "(なし)" } else { &given }));
        let message = format!("思わぬエラーが起きました(記録番号 {reference})。もう一度やってもだめなときは、この番号を管理者に伝えてください。");
        if guarded(&ask.path) {
            return Answer::json_ascii(500, &json!({"error": {"code": "internal", "message": message, "ref": reference}}));
        }
        Answer::new(500, "text/html; charset=utf-8", format!("<!doctype html><meta charset='utf-8'><title>エラー</title><p>{message}</p>"))
    }

    /// 同じ断りが続いていれば `None`。まとめて言うときは、省いた数
    fn repeated(&self, key: (u16, String, String)) -> Option<u32> {
        let (mut all, now) = (held(&self.repeats), Instant::now());
        if let Some((from, skipped)) = all.get_mut(&key).filter(|(from, _)| now.duration_since(*from) < REPEAT) {
            let _ = from;
            *skipped += 1;
            return None;
        }
        let skipped = all.insert(key, (now, 0)).map_or(0, |(_, n)| n);
        if all.len() > 500 {
            all.retain(|_, (from, _)| now.duration_since(*from) < REPEAT);
        }
        Some(skipped)
    }

    fn note(&self, ask: &Ask, a: &Answer, took: Duration) {
        let (method, path, status) = (&ask.method, &ask.path, a.status);
        let tail = |t: String| if t.is_empty() { t } else { format!(" | {t}") };
        if status >= 500 {
            return; // 記録番号付きで残している
        }
        if status >= 400 {
            let body: J = serde_json::from_slice(&a.body).unwrap_or_default();
            let word = |k: &str| body["error"][k].as_str().unwrap_or("").to_string();
            let (code, message) = (word("code"), word("message"));
            let Some(skipped) = self.repeated((status, code.clone(), path.clone())) else { return };
            let more = if skipped > 0 { format!("(前の60秒に同じ断りがあと{skipped}回)") } else { String::new() };
            let or = |t: String| if t.is_empty() { "-".to_string() } else { t };
            log::info(REQUEST, &format!("断りました {method} {path} → {status} {}: {}{}{more}", or(code), or(message), tail(summary(ask))));
        } else if !reads(ask) && !QUIET.contains(&path.as_str()) {
            log::info(REQUEST, &format!("操作 {method} {path} → {status} ({:.0}ms){}", took.as_secs_f64() * 1000.0, tail(summary(ask))));
        } else if took >= SLOW {
            log::warn(REQUEST, &format!("遅い応答 {method} {path} → {status} ({:.0}ms)", took.as_secs_f64() * 1000.0));
        }
    }
}

thread_local!(static TRACE: std::cell::RefCell<String> = std::cell::RefCell::new("-".into()));
/// いま答えている要求の番号
fn trace() -> String {
    TRACE.with(|t| t.borrow().clone())
}

impl Inside for Calendar {
    fn start(self: Arc<Self>) -> Result<(), Failure> {
        *held(&self.me) = Arc::downgrade(&self);
        self.prepare().map_err(|f| {
            self.diary.put(LAUNCHER, Level::Error, "-", "", &format!("起動に失敗: {} / {}", f.message, f.hint));
            Failure { log_dir: self.diary.folder(), ..f }
        })?;
        self.info("bridge", "外枠からの要求を受け付けます(ポートは使いません)");
        let me = self.clone();
        std::thread::spawn(move || log::with(me.diary.sink("-"), || {
            if catch_unwind(AssertUnwindSafe(|| me.build())).is_err() {
                me.mark_error("初期化に失敗しました: 思わぬ失敗");
            }
        }));
        Ok(())
    }

    fn answer(&self, ask: &Ask) -> Answer {
        if ask.body.len() > MAX_BODY {
            return http::too_large(MAX_BODY / 1024 / 1024);
        }
        let mut ask = ask.clone();
        let looking = ask.method == "HEAD";
        if looking {
            ask.method = "GET".into();
        }
        let (number, from) = (format!("r={}", new_id(6)), Instant::now());
        TRACE.with(|t| t.replace(number.clone()));
        let mut a = log::with(self.diary.sink(&number), || {
            let done = catch_unwind(AssertUnwindSafe(|| self.route(&ask))).unwrap_or_else(|_| Err("処理が途中で止まりました".into()));
            let a = done.unwrap_or_else(|why| self.failed(&ask, &why));
            self.note(&ask, &a, from.elapsed());
            a
        });
        TRACE.with(|t| t.replace("-".into()));
        if guarded(&ask.path) {
            a.set("Cache-Control", "no-store");
        }
        a.set("Referrer-Policy", "no-referrer");
        a.set("X-Content-Type-Options", "nosniff");
        if looking {
            a.body.clear();
        }
        a
    }

    fn close(&self) {
        let mut closed = held(&self.closed); // 2回目は、1回目が済むのを待つ
        if std::mem::replace(&mut *closed, true) {
            return;
        }
        self.stopping.store(true, Ordering::SeqCst);
        log::with(self.diary.sink("-"), || {
            self.flush(CLOSE_SEND);
            if let Some(b) = self.business.get() {
                b.stop();
            }
            self.remote.leave();
            self.info(LAUNCHER, "終了しました(デスクトップ版)");
        });
        held(&self.guard).take();
    }
}
