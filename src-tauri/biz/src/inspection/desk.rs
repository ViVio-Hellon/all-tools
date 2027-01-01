//! 点検表を、exe の中だけで動かす(Python を起こさない)。元: `start_app.py` `server.py` `boot_server.py` `app/__init__.py` `app/routes/*`

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Map, Value as J};

use super::conf::{text_or_empty, truthy};
use super::diary::{self, Diary};
use super::distribution::Places;
use super::list::Tell as Listen;
use super::out::{fresh_ref, with_request, Out, Refusal};
use super::{demo, Ask as Work, Boot, Business, Reply};
use crate::app_conf::AppConf;
use crate::boot_page::BootPage;
use crate::http::{same, Answer, Ask};
use crate::log::{self, Level};
use crate::native::{env, Failure, Inside, Said, Setup};
use crate::pyjson::{dumps, py_str};
use crate::pynum::strip;
use crate::pystr::head;
use crate::remote_stop::{self, Desk, Hooks};
use crate::templates::Pages;
use crate::ui_memory::{self, ApplyError, Memory};
use crate::{home, pyos};

const LAUNCHER: &str = "launcher";
const FRAME_ANCESTORS: &str = "frame-ancestors 'self' http://127.0.0.1:* http://localhost:*";
const SUBDIRS: [&str; 7] = ["runtime", "logs", "pycache", "cache", "work", "backup", "data"];
const STEPS: [(&str, &str); 4] = [("env", "実行環境を確認"), ("prepare", "アプリを準備"), ("scan", "点検表フォルダ"), ("done", "完了")];
const SCAN_LIMIT: Duration = Duration::from_secs(60);
const SHUTDOWN_DELAY: Duration = Duration::from_millis(400);
const CLOSE_LIMIT: Duration = Duration::from_secs(60);
const ALIVE_MS: i64 = 20_000;
const MAX_BODY: usize = 64 * 1024 * 1024;
const RECENT_DAYS: i64 = 7;
const CLIENT_KINDS: [&str; 4] = ["js_error", "unhandled", "offline", "api_error"];
const CLIENT_LIMIT: usize = 30;
const CLIENT_WINDOW: Duration = Duration::from_secs(600);

/// 画面に見せる進み
struct Stage {
    ready: bool,
    text: String,
    key: &'static str,
    error: String,
}

/// 一覧の進みは、画面が聞きに来たときに答える
struct Quiet;
impl Listen for Quiet {
    fn status(&self, _: J) {}
    fn inventory(&self, _: Option<J>) {}
}

pub struct Inspection {
    setup: Setup,
    conf: AppConf,
    local: PathBuf,
    diary: Arc<Diary>,
    remote: Arc<Desk>,
    memory: Memory,
    pages: Pages,
    stage: Mutex<Stage>,
    business: OnceLock<Arc<Business>>,
    began: Instant,
    began_at: f64,
    stopping: AtomicBool,
    closed: Mutex<bool>,
    guard: Mutex<Option<Box<dyn Any + Send + Sync>>>,
    /// 画面ごとの、画面から届いた不具合の時刻
    seen: Mutex<VecDeque<(String, VecDeque<Instant>)>>,
    /// 最後に合わせた、ログの保存先・保存日数
    logs_at: Mutex<Option<[J; 2]>>,
}

type Done = Result<Answer, Refusal>;

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn ok(v: J) -> Done {
    Ok(Answer::json(200, &v))
}

fn error_body(code: &str, message: &str, detail: Option<&str>, reference: &str) -> J {
    let mut error = json!({"code": code, "message": message, "ref": reference});
    if let Some(detail) = detail.filter(|d| !d.is_empty()) {
        error["detail"] = detail.into();
    }
    json!({"error": error})
}

/// 操作の名前(`/api/settings/logs` → `settings.logs`)
fn op_name(path: &str) -> String {
    let name = path.strip_prefix("/api/").unwrap_or_else(|| path.trim_matches('/'));
    let name = name.split("/image/").next().unwrap_or("").split("/pdf/").next().unwrap_or("").replace('/', ".");
    if name.is_empty() { "page".into() } else { name }
}

/// その道で使える呼び方
fn methods(path: &str) -> &'static [&'static str] {
    match path {
        "/" | "/api/health" | "/api/logs" | "/api/logs/find" | "/api/diagnostics" => &["GET"],
        "/api/alive" | "/api/shutdown" | "/api/settings/logs" | "/api/logs/open-folder" | "/api/client-log" => &["POST"],
        "/api/settings" => &["GET", "POST"],
        path if Business::owns("GET", path) => &["GET"],
        path if Business::owns("POST", path) => &["POST"],
        _ => &[],
    }
}

fn prune_dirs(folder: &Path, older: Duration) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > older);
        let path = entry.path();
        if old {
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
}

fn from_env(name: &str, other: PathBuf) -> PathBuf {
    std::env::var(name).ok().filter(|t| !t.trim().is_empty()).map_or(other, |t| t.trim().into())
}

impl Inspection {
    pub fn new(setup: Setup) -> Arc<Self> {
        let conf = AppConf::load(&from_env("INSPECTION_APP_CONFIG", setup.dir.join("config").join("app.json")), &json!({
            "app_id": "nlm.inspection-sheet-print", "display_name": "点検表 選択・印刷", "version": "0.0.0", "monitor_level": 2,
            "local_dir_name": "InspectionSheetPrint", "server": {"host": "127.0.0.1", "port": 8781, "port_retry": 3},
            "monitoring": {"health_poll_seconds": 15, "job_poll_ms": 500}}));
        let local = home::local_root("INSPECTION_LOCAL_DIR", &conf.text("local_dir_name"));
        let data = local.join("data");
        let remote = Desk::new(remote_stop::Setup {
            app: "点検表".into(), app_id: "inspection".into(), version: conf.version(), local_root: Some(local.clone()),
            bundle: Some(setup.bundle.clone()), hosted: true, default_shared: setup.default_shared.clone(), root: None, log: LAUNCHER,
            env: env(&setup), pid: std::process::id(),
        });
        Arc::new(Self {
            diary: Diary::new(local.join("logs"), data.join("user_settings.json"), &conf.version()),
            remote,
            memory: Memory::new(&data, &[], &[], "inspection.theme_default"),
            pages: Pages::new(&setup.dir.join("app").join("templates"), &conf.version()),
            stage: Mutex::new(Stage { ready: false, text: "アプリを準備中".into(), key: "prepare", error: String::new() }),
            business: OnceLock::new(),
            began: Instant::now(),
            began_at: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()),
            stopping: AtomicBool::new(false),
            closed: Mutex::new(false),
            guard: Mutex::new(None),
            seen: Mutex::default(),
            logs_at: Mutex::default(),
            setup, conf, local,
        })
    }

    fn info(&self, name: &str, text: &str) {
        self.diary.write(name, Level::Info, text);
    }

    fn warn(&self, name: &str, text: &str) {
        self.diary.write(name, Level::Warning, text);
    }

    fn mark(&self, text: &str, key: &'static str) {
        let mut s = held(&self.stage);
        (s.text, s.key) = (text.into(), key);
    }

    fn mark_error(&self, message: &str) {
        {
            let mut s = held(&self.stage);
            s.error = message.into();
            if self.business.get().is_some() {
                s.text = "起動に失敗しました".into();
            }
        }
        self.diary.write("server", Level::Error, &format!("起動エラー: {message}"));
    }

    fn mark_ready(&self) {
        {
            let mut s = held(&self.stage);
            (s.ready, s.text, s.key) = (true, "起動完了".into(), "done");
        }
        self.info("server", "準備状態: ready=True stage=起動完了");
    }

    // --- 起動 ---

    fn prepare(&self) -> Result<(), Failure> {
        for name in SUBDIRS {
            let dir = self.local.join(name);
            std::fs::create_dir_all(&dir).map_err(|e| Failure {
                message: format!("作業用フォルダを作れません: {}", pyos::error_text(&e, &dir)),
                hint: "書き込みの権限があるか、ディスクの空きがあるか確認してください。".into(), ..Failure::default()
            })?;
        }
        let probe = self.local.join("runtime").join(".write-test");
        std::fs::write(&probe, "ok").and_then(|_| std::fs::remove_file(&probe)).map_err(|e| Failure {
            message: format!("作業用フォルダに書き込めません: {}", self.local.display()), hint: pyos::error_text(&e, &probe), ..Failure::default()
        })?;
        if !self.conf.load_error.is_empty() {
            self.warn(LAUNCHER, &format!("{} — 既定値で起動します", self.conf.load_error));
        }
        self.info(LAUNCHER, &"=".repeat(60));
        self.info(LAUNCHER, &format!("起動: pid={} 版={}", std::process::id(), self.conf.version()));
        self.info(LAUNCHER, "動かし方: 日報複合ツールの exe の中(Rust)");
        self.info(LAUNCHER, &format!("アプリ本体: {}", self.setup.dir.display()));
        self.info(LAUNCHER, &format!("ローカル領域: {}", self.local.display()));
        let guard = (self.setup.claim)(&self.conf.text("app_id"), &self.local).map_err(|browser| {
            let (message, hint) = if browser {
                self.warn(LAUNCHER, "ブラウザ版が動いているので、デスクトップ版は起動しません");
                ("点検表のブラウザ版が動いています", "ブラウザ版とデスクトップ版は同時には使えません。\
                  ブラウザの画面の「終了」(または stop.bat)で閉じてから、このタブの「もう一度開く」を押してください。")
            } else {
                ("点検表がほかの窓で動いています", "開いている窓をお使いください。")
            };
            Failure { message: message.into(), hint: hint.into(), ..Failure::default() }
        })?;
        *held(&self.guard) = Some(guard);
        Ok(())
    }

    /// 待機画面を出したあとの準備
    fn build(self: &Arc<Self>) {
        self.info(LAUNCHER, &format!("待機画面まで {:.2}秒(デスクトップ版)", self.began.elapsed().as_secs_f64()));
        if let Some(why) = self.remote.gate() {
            return self.mark_error(&why); // 入口も止まっているので、理由を出したまま待つ
        }
        let demo_root = if self.setup.demo {
            match demo::ensure(&self.local.join("work")) {
                Ok(root) => root,
                Err(why) => {
                    self.mark_error(&format!("アプリを組み立てられませんでした: {why}"));
                    return self.watch(true);
                }
            }
        } else {
            String::new()
        };
        if self.setup.demo {
            self.info("app", &format!("模擬モード: 見本フォルダ {demo_root} を使用します"));
        }
        let (diary, me) = (self.diary.clone(), Arc::downgrade(self));
        let business = Arc::new(Business::new(self.boot(demo_root), Out::new(move |r| drop(diary.take(r))), Box::new(Quiet), move |note| {
            if let (Some(me), Some(given)) = (me.upgrade(), note.get("settings")) {
                me.logs_follow(given);
            }
        }));
        if self.stopping.load(Ordering::SeqCst) {
            return; // 起動の途中で閉じた
        }
        let _ = self.business.set(business.clone());
        self.info("app", &format!("create_app: 模擬={}", self.setup.demo));
        self.watch(false);
        self.mark("アプリを準備中", "prepare");
        prune_dirs(&self.local.join("work").join("excel_jobs"), Duration::from_secs(86_400));
        if let Err(r) = business.start() {
            return self.mark_error(&format!("初期化に失敗しました: {} {}", r.message, r.detail.unwrap_or_default()));
        }
        let pruned = self.diary.prune();
        if pruned > 0 {
            self.info("app", &format!("保存日数を過ぎたログを {pruned} 件削除しました"));
        }
        self.mark("点検表フォルダを確認中", "scan");
        if business.list.inventory().is_none() {
            business.list.wait(SCAN_LIMIT);
            if business.list.status()["state"] == "scanning" {
                self.warn(LAUNCHER, "点検表フォルダの確認が 60秒 で終わらないので、先に画面を開きます");
            }
        }
        self.mark_ready();
        let logs = self.diary.status();
        self.diary.record("startup", "ok", "", "", fields(json!({
            "seconds": (self.began.elapsed().as_secs_f64() * 100.0).round() / 100.0, "edition": "デスクトップ版", "engine": "Rust",
            "app_root": self.setup.dir.display().to_string(), "log_dir": logs["dir"], "log_fallback": logs["fallback_reason"],
            "folder": business.settings.effective_root(), "demo": self.setup.demo, "printer": super::proc::default_printer(), "excel": business.excel()})));
    }

    fn boot(&self, forced_root: String) -> Boot {
        let (root, dir) = (&self.setup.bundle, &self.setup.dir);
        let own = dir.join("配布設定");
        let at = from_env("INSPECTION_DISTRIBUTION_DIR", own.clone());
        let integrated = match std::env::var("ALLTOOLS_DISTRIBUTION_DIR").ok().filter(|t| !t.trim().is_empty()) {
            Some(custom) => Some(PathBuf::from(custom.trim()).join("日報複合ツール.json")),
            None => (at == own).then(|| root.join("配布設定").join("日報複合ツール.json")),
        };
        let inside = at.parent().is_some_and(|tool| tool.parent().is_some_and(|t| pyos::file_name(t) == "tools" && t.parent().is_some_and(|r| r.join("config").join("tools.json").is_file())));
        let named = |p: &Path| pyos::file_name(p);
        let shown = if inside {
            format!("日報複合ツールの一式の中の「tools\\{}\\{}」に入っています({})。配るときは一式の scripts\\make_dist.bat を実行してください\
                     (大設定と各ツールの配布設定がまとめて入ります。大設定の「配布設定」に一覧があります)。",
                    at.parent().map_or_else(String::new, named), named(&at), at.display())
        } else {
            String::new()
        };
        Boot {
            data_dir: self.local.join("data"), backup_dir: self.local.join("backup"), cache_dir: self.local.join("cache"),
            runtime_dir: self.local.join("runtime"), config: from_env("INSPECTION_BUSINESS_CONFIG", dir.join("config").join("inspection.json")),
            worker: dir.join("app").join("vbscript").join("excel_worker.vbs"), forced_root, demo: self.setup.demo,
            admin_default: std::env::var("INSPECTION_ADMIN_PASSWORD").unwrap_or_else(|_| crate::admin_password::FIRST.into()),
            places: Places {
                dir: at, integrated, integrated_where: shown, app_id: self.conf.text("app_id"), display_name: self.conf.text("display_name"),
                version: self.conf.version(), node: pyos::host_name(), pid: u64::from(std::process::id()),
            },
        }
    }

    /// 設定が変わった。ログの保存先・保存日数を合わせる
    fn logs_follow(&self, given: &J) {
        let wanted = [diary::KEY_DIR, diary::KEY_KEEP].map(|k| given["values"].get(k).cloned().unwrap_or_default());
        if held(&self.logs_at).replace(wanted.clone()).is_some_and(|before| before == wanted) {
            return;
        }
        let why = text_or_empty(given.get("load_error"));
        if !why.is_empty() {
            return self.warn("app", &format!("設定ファイルを読めないため、ログの保存先・保存日数は替えません: {why}"));
        }
        self.diary.apply(Some(&wanted[0]), Some(&wanted[1]));
    }

    fn watch(self: &Arc<Self>, bare: bool) {
        let me = Arc::downgrade(self);
        let business = {
            let me = me.clone();
            move || me.upgrade().and_then(|me| me.business.get().cloned())
        };
        let (left, keep, writing) = (business.clone(), business.clone(), business);
        let stop = Arc::new(move || if let Some(me) = me.upgrade() { me.stop() });
        let mut hooks = Hooks::new(stop, Arc::new(move || Some(if bare { vec![] } else { left().map_or_else(Vec::new, |b| b.busy_labels()) })), "desktop");
        if !bare {
            hooks.before_force = Some(Arc::new(move || Some(keep().map_or_else(Vec::new, |b| {
                if b.busy_labels().is_empty() {
                    return vec![];
                }
                let s = b.printing_status();
                let what = if s["active"] == true {
                    let message = text_or_empty(s.get("message"));
                    format!("印刷({}/{}{})", s["current_index"], s["total"], if message.is_empty() { String::new() } else { format!("・{message}") })
                } else {
                    "印刷・プレビュー".into()
                };
                vec![format!("途中で止めた{what}は、点検表の画面でもう一度行ってください(印刷済みの枚数を確かめてから)。")]
            }))));
            hooks.writing = Some(Arc::new(move || Some(writing().map_or_else(Vec::new, |b| b.printing_labels()))));
        }
        self.remote.watch(hooks, !bare);
    }

    /// 「終了してよい」を外枠へ(1度だけ)
    fn stop(&self) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            (self.setup.tell)(Said::Quit);
        }
    }

    // --- 要求に答える ---

    /// まだ準備の途中(待機画面だけ)
    fn starting(&self, ask: &Ask) -> Answer {
        let plain = |status: u16, v: J| {
            let mut a = Answer::new(status, "application/json; charset=utf-8", dumps(&v));
            a.set("Cache-Control", "no-store");
            a
        };
        match ask.path.as_str() {
            "/api/health" => {
                let s = held(&self.stage);
                plain(200, json!({"app_id": self.conf.text("app_id"), "display_name": self.conf.text("display_name"), "version": self.conf.version(), "port": 0,
                                  "pid": std::process::id(), "ready": false, "stage": s.text, "stage_key": s.key, "startup_error": s.error, "uptime_sec": 0.0}))
            }
            "/" | "" => {
                let mut a = Answer::html(self.boot_page("/"));
                a.set("Cache-Control", "no-store");
                a
            }
            "/api/shutdown" => {
                let given = Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).or(ask.arg("t")).unwrap_or("");
                if ask.method != "POST" || !same(given, &self.setup.token) {
                    return plain(403, json!({"stopped": false, "error": {"code": "forbidden", "message": "起動トークンが違います"}}));
                }
                let check = ask.json(true).is_some_and(|b| truthy(b.get("check")));
                if check {
                    return plain(200, json!({"stopped": false, "can_stop": true}));
                }
                self.info("boot_server", "待機画面で停止要求を受け付けました(本体はまだ/組み立てに失敗)");
                self.stop();
                plain(200, json!({"stopped": true, "message": "終了します"}))
            }
            _ => plain(503, json!({"error": {"code": "starting", "message": "起動しています。しばらくお待ちください。"}})),
        }
    }

    fn boot_page(&self, home: &str) -> String {
        BootPage {
            display_name: &self.conf.text("display_name"), version_label: &self.conf.version_label(), token: &self.setup.token, app_id: &self.conf.text("app_id"),
            poll_ms: self.conf.int("monitoring.job_poll_ms"), home, log_dir: &self.diary.log_dir().display().to_string(), steps: &STEPS,
        }.render(&self.setup.dir)
    }

    fn refuse(&self, ask: &Ask, reference: &str, r: &Refusal) -> Answer {
        if r.code != "SUPERSEDED" {
            let mut more = json!({"code": r.code, "message": r.message, "detail": r.detail.as_deref().unwrap_or(""),
                                  "status": r.status, "method": ask.method, "path": ask.path});
            if let (Some(o), Some(extra)) = (more.as_object_mut(), &r.context) {
                o.extend(extra.as_ref().clone());
            }
            self.diary.record(&op_name(&ask.path), if r.status >= 500 { "ng" } else { "refused" }, reference, ask.head("x-screen-id"), fields(more));
        }
        // 思わぬ失敗・通せない要求の理由は、画面には出さない(記録にはある)
        let detail = r.detail.as_deref().filter(|_| !["server_error", "bad_host", "cross_origin", "bad_token"].contains(&r.code.as_str()));
        Answer::json(r.status, &error_body(&r.code, &r.message, detail, reference))
    }

    /// 通してよい要求か
    fn check(&self, ask: &Ask) -> Result<(), Refusal> {
        let host = ask.head("host");
        if !["127.0.0.1", "localhost", "app.localhost"].contains(&host.split(':').next().unwrap_or("")) {
            self.warn("app", &format!("Host不一致で拒否: {host}"));
            return Err(Refusal::new(400, "bad_host", "このアドレスからは利用できません").detail(host));
        }
        if !ask.path.starts_with("/api/") {
            return Ok(());
        }
        let site = ask.head("sec-fetch-site");
        if !matches!(site, "" | "same-origin" | "none") {
            self.warn("app", &format!("別オリジンからの要求を拒否: {site} {}", ask.path));
            return Err(Refusal::new(403, "cross_origin", "別のページからは利用できません").detail(format!("Sec-Fetch-Site={site} Origin={}", ask.head("origin"))));
        }
        let given = Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).or(ask.arg("t")).unwrap_or("");
        if !matches!(ask.path.as_str(), "/api/health" | "/api/alive") && !same(given, &self.setup.token) {
            self.warn("app", &format!("トークン不一致で拒否: {}", ask.path));
            return Err(Refusal::new(401, "bad_token", "この画面は無効になりました。アプリを開き直してください").detail("起動し直す前に開いていた画面か、ほかのページからの要求"));
        }
        Ok(())
    }

    fn route(&self, business: &Business, ask: &Ask, reference: &str) -> Done {
        self.check(ask)?;
        if ask.path == ui_memory::PATH {
            return Ok(self.ui_memory(ask));
        }
        let allowed = methods(&ask.path);
        if allowed.is_empty() {
            return Ok(Answer::json(404, &error_body("not_found", "ページが見つかりません", None, reference)));
        }
        if !allowed.contains(&ask.method.as_str()) {
            return Ok(Answer::new(405, "text/html; charset=utf-8", "<!doctype html>\n<html lang=en>\n<title>405 Method Not Allowed</title>\n\
                                  <h1>Method Not Allowed</h1>\n<p>The method is not allowed for the requested URL.</p>\n"));
        }
        match ask.path.as_str() {
            "/" => self.main_page(business),
            "/api/health" => ok(self.health(business, ask)),
            "/api/alive" => ok(json!({"ok": true, "watching": false})),
            "/api/shutdown" => self.shutdown(business, ask),
            "/api/logs" => ok(self.logs(json!({}))),
            "/api/settings/logs" => self.update_logs(business, ask),
            "/api/logs/find" => self.find(ask),
            "/api/logs/open-folder" => self.open_folder(),
            "/api/client-log" => self.client_log(ask),
            "/api/diagnostics" => ok(json!({
                "ok": true,
                "app": {"app_id": self.conf.text("app_id"), "version": self.conf.version(), "pid": std::process::id(), "python": "", "engine": "Rust",
                        "app_root": self.setup.dir.display().to_string(), "port": 0, "started_at": self.began_at, "demo": self.setup.demo, "edition": self.setup.view},
                "paths": {"local_root": self.local.display().to_string(), "logs": self.diary.status(), "cache": self.local.join("cache").display().to_string()},
                "excel": business.office_state(), "printer": super::proc::default_printer(), "scan": business.list.status(), "settings": business.settings.to_dict()})),
            _ => Ok(match business.answer(&Work { method: &ask.method, path: &ask.path, query: &ask.query, screen: ask.head("x-screen-id"), body: ask.fields() })? {
                Reply::Json(status, v) => Answer::json(status, &v),
                Reply::File { data, mime, name } => {
                    // 字で書かれた形には文字の種類を添える
                    let typed = if mime.starts_with("text/") || mime.ends_with("+xml") { format!("{mime}; charset=utf-8") } else { mime };
                    let mut a = Answer::new(200, &typed, data);
                    a.set("Cache-Control", "private, max-age=86400");
                    if let Some(name) = name {
                        // PDF は画面の中に出す(ダウンロードにしない)。名前の日本語は `filename*`(RFC 5987)
                        let quoted: String = format!("{name}.pdf").bytes()
                            .map(|b| if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
                        a.set("Content-Disposition", format!("inline; filename=\"preview.pdf\"; filename*=UTF-8''{quoted}"));
                    }
                    a
                }
            }),
        }
    }

    fn main_page(&self, business: &Business) -> Done {
        if !held(&self.stage).ready {
            return Ok(Answer::html(self.boot_page(&format!("/?t={}", self.setup.token))));
        }
        let (version, theme) = (self.conf.version(), business.settings.theme_choice());
        let right = version.split('.').collect::<Vec<_>>();
        let problem = if right.len() == 3 && right.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            String::new()
        } else {
            format!("版の書き方が違います: {}。config/app.json の version は「1.0.0」のように数字3つで書いてください。", crate::pyjson::py_repr(&json!(version)))
        };
        let screen: String = (0..16).map(|_| char::from_digit(super::out::random_below(16) as u32, 16).unwrap_or('0')).collect();
        let values = json!({
            "token": self.setup.token, "screen_id": screen, "display_name": self.conf.text("display_name"), "version_label": self.conf.version_label(),
            "version": version, "version_problem": problem, "dark": theme == "dark", "theme_chosen": theme != "default", "theme": theme,
            "demo": self.setup.demo, "max_copies": business.max_copies(), "health_poll_ms": self.conf.int("monitoring.health_poll_seconds") * 1000,
            "alive_poll_ms": ALIVE_MS, "job_poll_ms": self.conf.int("monitoring.job_poll_ms")});
        let tag = self.memory.tag(&self.setup.token, ui_memory::shell_theme(&self.setup.alltools_settings));
        self.pages.render("main.html", &values, &[("ui_memory_tag", tag)]).map(Answer::html).map_err(Refusal::server)
    }

    fn health(&self, business: &Business, ask: &Ask) -> J {
        let job = business.running_note();
        let remote = self.remote.from_query(|name| ask.arg(name).map(String::from));
        let s = held(&self.stage);
        json!({
            "app_id": self.conf.text("app_id"), "display_name": self.conf.text("display_name"), "version": self.conf.version(),
            "app_root": self.setup.dir.display().to_string(), "port": 0, "edition": self.setup.view, "pid": std::process::id(),
            "ready": s.ready, "stage": s.text, "stage_key": s.key, "startup_error": s.error,
            "uptime_sec": (self.began.elapsed().as_secs_f64() * 10.0).round() / 10.0, "version_on_disk": self.conf.version_on_disk(),
            "job": job, "remote_stop": remote})
    }

    fn shutdown(&self, business: &Business, ask: &Ask) -> Done {
        let body = ask.fields();
        let force = truthy(body.get("force"));
        let running = business.busy_labels();
        if !running.is_empty() && !force {
            return Ok(Answer::json(409, &json!({"stopped": false, "reason": "busy", "running": running,
                                                "message": format!("{}の途中です。中断して終了しますか?", running.join("・"))})));
        }
        if truthy(body.get("check")) {
            let failed = if force { self.remote.keep_for_force() } else { String::new() };
            if !failed.is_empty() {
                return Ok(Answer::json(409, &json!({"stopped": false, "reason": "keep_failed", "running": [failed], "message": failed})));
            }
            return ok(json!({"stopped": false, "can_stop": true}));
        }
        self.info("app.routes.health", &format!("停止要求を受け付けました (force={})", py_str(&force.into())));
        let by = if ask.head("x-screen-id").is_empty() { "stop.bat・ほかのプログラム" } else { "画面の「終了」" };
        self.note("shutdown.request", json!({"force": force, "by": by, "busy": if force { json!(running) } else { J::Null }}));
        let tell = self.setup.tell.clone();
        if !self.stopping.swap(true, Ordering::SeqCst) {
            std::thread::spawn(move || {
                std::thread::sleep(SHUTDOWN_DELAY);
                tell(Said::Quit);
            });
        }
        ok(json!({"stopped": true, "message": "終了します"}))
    }

    /// いま答えている要求の番号で、出来事を残す。返すのはその番号
    fn note(&self, op: &str, more: J) -> String {
        let (reference, screen) = super::out::current();
        self.diary.record(op, "info", &reference, &screen, fields(more))
    }

    fn ui_memory(&self, ask: &Ask) -> Answer {
        let error = |status: u16, code: &str, message: &str| Answer::json(status, &json!({"error": {"code": code, "message": message}}));
        match ask.method.as_str() {
            "GET" => Answer::json(200, &json!({"values": self.memory.values()})),
            "POST" if ask.body.len() > ui_memory::MAX_BODY => error(413, "too_large", "大きすぎます"),
            "POST" => match self.memory.apply(&ask.json(true).unwrap_or_default()) {
                Ok(values) => Answer::json(200, &json!({"values": values})),
                Err(ApplyError::Refused(why)) => error(400, "refused", why),
                Err(ApplyError::Io(e)) => error(500, "write_failed", &format!("この端末に残せませんでした: {e}")),
            },
            _ => error(405, "method", "使えない呼び方です"),
        }
    }

    fn logs(&self, more: J) -> J {
        let recent: Vec<J> = self.diary.read(RECENT_DAYS, false, "", 2000).into_iter()
            .filter(|e| matches!(e.get("result").and_then(J::as_str), Some("ng" | "refused"))).take(100).map(J::Object).collect();
        let mut out = json!({"ok": true, "logs": self.diary.status(), "recent": recent, "recent_days": RECENT_DAYS, "keep_days_range": [diary::KEEP.0, diary::KEEP.1]});
        out.as_object_mut().expect("辞書").extend(fields(more));
        out
    }

    fn update_logs(&self, business: &Business, ask: &Ask) -> Done {
        let body = ask.fields();
        let before = self.diary.status()["dir"].clone();
        let mut updates = Map::new();
        if truthy(body.get("reset_log_dir")) {
            updates.insert(diary::KEY_DIR.into(), J::Null);
        } else if let Some(given) = body.get("log_dir") {
            let folder = diary::normalize_dir(Some(given));
            if folder.is_empty() {
                return Err(Refusal::new(400, "EMPTY_FOLDER", "ログの保存先を入力してください。"));
            }
            if let Some(problem) = self.diary.check_dir(&folder) {
                return Err(Refusal::new(422, "LOG_DIR_UNWRITABLE", "そのフォルダにはログを書けません。").detail(format!("{folder}: {problem}")));
            }
            updates.insert(diary::KEY_DIR.into(), folder.into());
        }
        if let Some(given) = body.get("keep_days") {
            let bad = |message: String| Refusal::new(400, "BAD_KEEP_DAYS", message);
            let days = diary::py_int(given).ok_or_else(|| bad("保存日数は数字で入力してください。".into()))?;
            if !(diary::KEEP.0..=diary::KEEP.1).contains(&days) {
                return Err(bad(format!("保存日数は {}～{} 日で入力してください。", diary::KEEP.0, diary::KEEP.1)));
            }
            updates.insert(diary::KEY_KEEP.into(), days.into());
        }
        if updates.is_empty() {
            return Err(Refusal::new(400, "NOTHING_TO_SAVE", "変える項目がありません。"));
        }
        business.save_logs(updates)?;
        let after = self.diary.apply(business.settings.get(diary::KEY_DIR).as_ref(), business.settings.get(diary::KEY_KEEP).as_ref());
        let requested = text_or_empty(after.get("requested"));
        self.note("settings.logs", json!({"before_dir": before, "after_dir": after["dir"], "keep_days": after["keep_days"],
                                          "requested": if requested.is_empty() { "(既定)".into() } else { requested }}));
        ok(self.logs(json!({"message": "ログの設定を保存しました。"})))
    }

    fn find(&self, ask: &Ask) -> Done {
        let reference = strip(ask.arg("ref").unwrap_or("")).to_uppercase();
        if reference.is_empty() {
            return Err(Refusal::new(400, "NO_REF", "問い合わせ番号を入力してください。"));
        }
        let mut rows = self.diary.read(RECENT_DAYS, false, &reference, 200);
        rows.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
        let first = rows.first().ok_or_else(|| {
            Refusal::new(404, "REF_NOT_FOUND", format!("問い合わせ番号 {reference} の記録が見つかりません。"))
                .detail("別の端末の番号なら、その端末のログの保存先(共有フォルダ)を指定すると探せます。")
        })?;
        let before: Vec<J> = self.diary.timeline(first).into_iter().filter(|e| e["ref"] != reference.as_str()).map(J::Object).collect();
        ok(json!({"ok": true, "ref": reference, "events": rows, "before": before}))
    }

    fn open_folder(&self) -> Done {
        let folder = self.diary.log_dir().display().to_string();
        if !cfg!(windows) {
            return Err(Refusal::new(501, "UNSUPPORTED", "この環境ではフォルダを開けません。").detail(folder));
        }
        match std::process::Command::new("explorer.exe").arg(&folder).spawn() {
            Ok(_) => ok(json!({"ok": true, "dir": folder})),
            Err(e) => Err(Refusal::new(500, "OPEN_FAILED", "ログのフォルダを開けませんでした。").detail(format!("{folder}: {e}"))),
        }
    }

    /// 画面で起きた不具合。同じ画面からは10分に30件まで
    fn client_log(&self, ask: &Ask) -> Done {
        let body = ask.fields();
        let kind = text_or_empty(body.get("kind"));
        if !CLIENT_KINDS.contains(&kind.as_str()) {
            return Err(Refusal::new(400, "BAD_KIND", "記録の種類が違います。"));
        }
        let screen = ask.head("x-screen-id");
        {
            let (mut all, now) = (held(&self.seen), Instant::now());
            let at = all.iter().position(|(s, _)| s == screen).unwrap_or_else(|| {
                all.push_back((screen.into(), VecDeque::new()));
                all.len() - 1
            });
            let times = &mut all[at].1;
            while times.front().is_some_and(|t| now.duration_since(*t) > CLIENT_WINDOW) {
                times.pop_front();
            }
            if times.len() >= CLIENT_LIMIT {
                return ok(json!({"ok": true, "recorded": false}));
            }
            times.push_back(now);
            if all.len() > 200 {
                all.pop_front();
            }
        }
        let text = |key: &str, limit: usize| head(&text_or_empty(body.get(key)), limit).to_string();
        let (reference, screen) = super::out::current();
        let made = self.diary.record(&format!("client.{kind}"), "ng", &reference, &screen, fields(json!({
            "message": text("message", 500), "detail": text("detail", 2000), "page": text("page", 200), "action": text("action", 200),
            "related_ref": text("ref", 40), "status": body.get("status").filter(|s| s.is_boolean() || s.is_i64() || s.is_u64()),
            "user_agent": head(ask.head("user-agent"), 200)})));
        ok(json!({"ok": true, "recorded": true, "ref": made}))
    }
}

fn fields(v: J) -> Map<String, J> {
    match v {
        J::Object(o) => o,
        _ => Map::new(),
    }
}

impl Inside for Inspection {
    fn start(self: Arc<Self>) -> Result<(), Failure> {
        let fail = |f: Failure| {
            self.diary.write(LAUNCHER, Level::Error, &format!("起動に失敗: {} / {}", f.message, f.hint));
            Failure { log_dir: self.diary.log_dir().display().to_string(), ..f }
        };
        self.prepare().map_err(fail)?;
        self.info("bridge", "外枠からの要求を受け付けます(ポートは使いません)");
        let me = self.clone();
        std::thread::spawn(move || log::with(me.diary.sink(), || {
            if catch_unwind(AssertUnwindSafe(|| me.build())).is_err() {
                me.mark_error("初期化に失敗しました: 思わぬ失敗");
            }
        }));
        Ok(())
    }

    fn answer(&self, ask: &Ask) -> Answer {
        if ask.body.len() > MAX_BODY {
            return Answer::new(413, "application/json; charset=utf-8",
                               dumps(&error_body("too_large", "送ったものが大きすぎます(上限 64MB)。小さくしてから送ってください", None, "")));
        }
        let looking = ask.method == "HEAD";
        let mut ask = ask.clone();
        if looking {
            ask.method = "GET".into();
        }
        let Some(business) = self.business.get() else { return self.starting(&ask) };
        let reference = fresh_ref();
        let work = || log::with(self.diary.sink(), || with_request(&reference, ask.head("x-screen-id"), || self.route(business, &ask, &reference)));
        let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
            self.diary.write("app", Level::Error, &format!("予期しないエラー [ref={reference}]: {} {}", ask.method, ask.path));
            Err(Refusal::server("思わぬ失敗"))
        });
        let mut a = done.unwrap_or_else(|r| self.refuse(&ask, &reference, &r));
        if ask.path.starts_with("/static/") {
            a.set("Cache-Control", if ask.arg("v").is_some_and(|v| !v.is_empty()) { "public, max-age=604800, immutable" } else { "no-cache" });
        } else if a.headers.iter().all(|(k, _)| k != "Cache-Control") {
            for (k, v) in [("Cache-Control", "no-store"), ("Pragma", "no-cache"), ("Expires", "0")] {
                a.set(k, v);
            }
        }
        for (k, v) in [("X-Content-Type-Options", "nosniff"), ("Content-Security-Policy", FRAME_ANCESTORS), ("Referrer-Policy", "no-referrer"), ("X-Request-Ref", &reference)] {
            a.set(k, v);
        }
        if ask.method == "GET" && !ask.path.starts_with("/api/") && !ask.path.starts_with("/static/") {
            let what = if held(&self.stage).ready && a.status == 200 { "業務画面" } else { "待機画面など" };
            self.info("bridge", &format!("画面 GET {} → {}({what})", ask.path, a.status));
        }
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
        log::with(self.diary.sink(), || {
            self.diary.record("shutdown", "info", "", "", fields(json!({"uptime_sec": self.began.elapsed().as_secs()})));
            if let Some(business) = self.business.get() {
                business.close("アプリの終了", CLOSE_LIMIT);
                self.info("app", "業務を終了しました(アプリの終了)");
            }
            self.remote.leave();
            self.info(LAUNCHER, &format!("終了しました(デスクトップ版・稼働 {:.0}秒)", self.began.elapsed().as_secs_f64()));
        });
        held(&self.guard).take();
    }
}
