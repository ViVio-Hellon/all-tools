//! 看板を、exe の中だけで動かす(Python を起こさない)。元: `start_app.py` `boot_server.py` `server.py`。画面の道は `doors.rs`

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local as Clock;
use serde_json::{json, Value as J};

use super::access::{grant_for, mark_line_applied, Grant};
use super::board::mode_name;
use super::conf::{Conf, Facts};
use super::desk::{Desk, SITE, VIEW, WAREHOUSE};
use super::diary::{Diary, Entry, KEEP_DAYS};
use super::doors::Doors;
use super::lines::line_info;
use super::presence::registered_line;
use super::screens::Screens;
use super::shared::SharedDb;
use super::store::{Fail, Source, Store};
use super::{marks, site, text};
use crate::app_conf::AppConf;
use crate::connection::{is_broken_db_error, set_aside_broken};
use crate::http::{Answer, Ask};
use crate::log::{self, Level};
use crate::native::{env, kit, Failure, Inside, Said, Setup};
use crate::pyjson::py_repr;
use crate::pynum::strip;
use crate::pypath::join;
use crate::remote_stop::{self, Hooks};
use crate::ui_memory::Memory;
use crate::{admin_password, home, pyos};

pub(super) const START: &str = "kanban.launcher";
const TITLE: &str = "資材発注看板システム";
const MODES: [&str; 3] = [SITE, WAREHOUSE, VIEW];
/// 前の回が送り終えるのを待つ上限
const LAST_CLOSE: Duration = Duration::from_secs(30);
const PATH_MANUAL: &str = "\\説明書\\看板システム説明書.html";

/// 前の回。開き直したとき、終わるのを待つ(同じ手元DB を2つで使わない)
static LAST: Mutex<Weak<Kanban>> = Mutex::new(Weak::new());

pub(super) fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) struct Stage {
    pub ready: bool,
    pub text: String,
    pub key: &'static str,
    pub error: String,
}

/// 開いたときに決まったこと
#[derive(Clone, Default)]
pub(super) struct Opened {
    pub mode: String,
    pub line: String,
    pub view_site: bool,
    /// 頼まれたモードで開けなかったわけ(画面の上に出す)
    pub notice: String,
}

pub struct Kanban {
    pub(super) setup: Setup,
    pub(super) conf: AppConf,
    pub(super) local: PathBuf,
    pub(super) facts: Facts,
    facts_json: J,
    pub(super) diary: Arc<Diary>,
    pub(super) remote: Arc<remote_stop::Desk>,
    pub(super) memory: Memory,
    pub(super) doors: Doors,
    pub(super) screens: Screens,
    pub(super) stage: Mutex<Stage>,
    pub(super) opened: OnceLock<Opened>,
    desk: Mutex<Option<Arc<Desk>>>,
    /// 画面の道を開けたか(それまでは待機画面だけ)
    built: AtomicBool,
    pub(super) began: Instant,
    stopping: AtomicBool,
    /// 終わり始めたか・終わり切ったか
    closing: AtomicBool,
    closed: (Mutex<bool>, Condvar),
    guard: Mutex<Option<kit::RuntimeLocks>>,
    pub(super) me: Mutex<Weak<Kanban>>,
}

fn named(name: &str) -> String {
    std::env::var(name).map_or_else(|_| String::new(), |t| strip(&t).into())
}

/// 空でない、はじめのもの
fn first(all: impl IntoIterator<Item = String>) -> String {
    all.into_iter().find(|t| !t.is_empty()).unwrap_or_default()
}

impl Kanban {
    fn app_conf(config: &Path) -> AppConf {
        AppConf::load(config, &json!({
            "app_id": "nlm.kanban-system", "display_name": TITLE, "version": "0.0.0", "monitor_level": 2, "local_dir_name": "KanbanSystem",
            "server": {"host": "127.0.0.1", "port_retry": 3, "roles": {SITE: {"port": 8741}, WAREHOUSE: {"port": 8751}, VIEW: {"port": 8761}}},
            "monitoring": {"health_poll_seconds": 15, "job_poll_ms": 300}}))
    }

    /// 大設定の「まとめて書き出す」
    pub fn export_usual(setup: &Setup) -> super::site::Outcome {
        let config = kit::from_env("KANBAN_APP_CONFIG", setup.dir.join("config").join("app.json"));
        let conf = Self::app_conf(&config);
        let local = home::local_root("KANBAN_LOCAL_DIR", &conf.text("local_dir_name"));
        super::site::export_usual(&Facts::new(&Self::gather(setup, &conf, &local, &config)), chrono::Local::now().naive_local())
    }

    pub fn new(setup: Setup) -> Arc<Self> {
        let config = kit::from_env("KANBAN_APP_CONFIG", setup.dir.join("config").join("app.json"));
        let conf = Self::app_conf(&config);
        let local = home::local_root("KANBAN_LOCAL_DIR", &conf.text("local_dir_name"));
        let facts_json = Self::gather(&setup, &conf, &local, &config);
        let facts = Facts::new(&facts_json);
        let remote = remote_stop::Desk::new(remote_stop::Setup {
            app: "看板".into(), app_id: "kanban".into(), version: conf.version(), local_root: Some(local.clone()), bundle: Some(setup.bundle.clone()), hosted: true,
            default_shared: setup.default_shared.clone(), root: None, log: START, env: env(&setup), pid: std::process::id(),
        });
        Arc::new(Self {
            diary: Diary::new(&conf.version_label(), &facts.me.pc, &facts.me.login),
            remote,
            memory: Memory::new(&local.join("data"), &["kanban.theme_choice", "kanban.settings.tab", "kanban.comments.fold", "save_out.folder"], &["kanban.comments.draft/"], "kanban.theme_default"),
            doors: Doors::new(&setup.dir),
            screens: Screens::default(),
            stage: Mutex::new(Stage { ready: false, text: "実行環境を確認中".into(), key: "env", error: String::new() }),
            opened: OnceLock::new(),
            desk: Mutex::new(None),
            built: AtomicBool::new(false),
            began: Instant::now(),
            stopping: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            closed: Default::default(),
            guard: Mutex::new(None),
            me: Mutex::new(Weak::new()),
            setup, conf, local, facts, facts_json,
        })
    }

    /// この PC の事情(置き場所・版・名前・組み込みの既定)
    fn gather(setup: &Setup, conf: &AppConf, local: &Path, config: &Path) -> J {
        let shown = |p: PathBuf| p.display().to_string();
        let base = || {
            let roaming = named("APPDATA");
            if !roaming.is_empty() {
                return Path::new(&roaming).join("KanbanSystem");
            }
            Path::new(&named(if cfg!(windows) { "USERPROFILE" } else { "HOME" })).join(".config").join("kanban_system")
        };
        let own = setup.dir.join("配布設定");
        let dist = kit::from_env("KANBAN_DISTRIBUTION_DIR", own.clone());
        let builtin = json!({
            "shared_db_path": "", "access_db_path": "", "history_db_path": "", "csv_dir": "", "accdb_path": "", "sqlite_path": "", "line": "", "mode": SITE, "admin_password_hash": "", "log_dir": "",
            "manual_path": format!("{}{PATH_MANUAL}", setup.default_shared), "import_on_startup": true, "export_interval_sec": 60, "import_interval_sec": 30, "mistake_minutes": 5,
            "refresh_interval_sec": 5, "frames_per_row": 4, "auto_print": false, "busy_timeout_ms": 8000, "max_retry": 3});
        let ports: serde_json::Map<String, J> = MODES.iter().map(|m| (m.to_string(), conf.int(&format!("server.roles.{m}.port")).into())).collect();
        json!({
            "config": "", "settings": shown(kit::from_env("KANBAN_CONFIG", base().join("config.json"))),
            "legacy": shown(kit::from_env("KANBAN_SETTINGS_DIR", setup.dir.join("data")).join("config.json")), "builtin": builtin,
            "shared": join(&setup.default_shared, "看板マスタ.sqlite3"), "admin_env": std::env::var("KANBAN_ADMIN_PASSWORD").unwrap_or_default(), "admin_hash": admin_password::first_hex(),
            "dist_whole": kit::integrated_file(&setup.bundle, dist == own).map(shown), "dist": shown(dist), "local": shown(local.into()),
            "login": first([named("KANBAN_LOGIN_ID"), named("USERNAME"), strip(&pyos::user_name().unwrap_or_default()).into()]),
            "pc": first([named("KANBAN_PC_NAME"), named("COMPUTERNAME"), strip(&pyos::host_name()).into()]), "host": pyos::host_name(),
            "started_at": SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()),
            "app": {"app_id": conf.text("app_id"), "version": conf.version(), "version_label": conf.version_label(), "version_problem": kit::version_problem(&conf.version(), "3.0.0"),
                    "path": shown(config.into()), "error": conf.load_error, "level": conf.int("monitor_level"), "ports": ports},
        })
    }

    pub(super) fn desk(&self) -> Option<Arc<Desk>> {
        held(&self.desk).clone()
    }
    pub(super) fn is_built(&self) -> bool {
        self.built.load(Ordering::SeqCst)
    }
    pub(super) fn mark(&self, text: &str, key: &'static str) {
        let mut s = held(&self.stage);
        (s.text, s.key) = (text.into(), key);
    }
    fn mark_error(&self, message: &str) {
        held(&self.stage).error = message.into();
        if self.is_built() {
            held(&self.stage).text = "起動に失敗しました".into();
        }
        log::error("kanban.server", &format!("起動エラー: {message}"));
    }

    // ---------------------------------------------------------------- 起動(受け付ける前)
    /// この端末の前提を、記録の先頭に残す
    fn describe(&self) {
        let c = &self.conf;
        let retry = c.int("server.port_retry");
        let ports = |m: &str| -> Vec<i64> { (0..=retry).map(|i| c.int(&format!("server.roles.{m}.port")) + i).collect() };
        log::info(START, &"=".repeat(60));
        log::info(START, &format!("起動します: {}", c.text("display_name")));
        let mut lines = vec![
            format!("アプリID      : {}", c.text("app_id")), format!("表示名        : {}", c.text("display_name")), format!("バージョン    : {}", c.version()),
            format!("監視レベル    : {}", c.int("monitor_level")), format!("設定ファイル  : {}", text(&self.facts.app, "path")), format!("アプリ本体    : {}", self.setup.dir.display()),
            format!("ローカル領域  : {}", self.local.display()),
        ];
        lines.extend(MODES.iter().map(|m| format!("ポート({}): {}  候補 {:?}", mode_name(m), c.int(&format!("server.roles.{m}.port")), ports(m))));
        if !c.load_error.is_empty() {
            lines.push(format!("【注意】{} — 既定値で動作しています", c.load_error));
        }
        for line in lines {
            log::info(START, &format!("  {line}"));
        }
    }

    /// 配布設定のうち、この端末に無い項目だけを読み込む
    fn distribute(&self) {
        log::info(START, &site::describe(&self.facts));
        let done = site::apply_on_start(&self.facts, Clock::now().naive_local());
        let kept = done.kept.join("、");
        if !done.applied.is_empty() {
            let more = if kept.is_empty() { String::new() } else { format!("(この端末にすでにあったので読まなかったもの: {kept})") };
            log::info(START, &format!("配布設定を読み込みました: {}{more}", done.applied.join("、")));
        } else if !kept.is_empty() {
            log::info(START, &format!("配布設定: この端末で決めた値なので読まなかったもの: {kept}(揃えるときは設定画面の「配布設定を読み込み直す」)"));
        } else if !done.ok {
            log::warn(START, &done.message);
        }
    }

    pub(super) fn sqlite_path(&self, conf: &Conf) -> String {
        first([conf.text("sqlite_path"), join(&self.facts.local_dir("data"), "kanban.sqlite3")])
    }
    fn open_store(&self, conf: &Conf) -> Result<Store, Failure> {
        let path = self.sqlite_path(conf);
        let open = || Store::open(&path, &self.facts.host, Duration::from_millis(conf.number("busy_timeout_ms")), conf.number("max_retry") as u32, Source::default());
        let fail = |e: Fail| Failure { message: String::from(e), ..Failure::default() };
        let broken = match open() {
            Err(Fail::Sql(e)) if is_broken_db_error(&e) => String::from(Fail::Sql(e)),
            done => return done.map_err(fail),
        };
        let at = Path::new(&path);
        let moved = set_aside_broken(at).map_err(|e| Failure {
            message: format!("作業用DBが壊れています({broken})。脇へよけることもできませんでした: {path}"),
            hint: format!("ほかに開いている看板の画面・プログラムを閉じてから、もう一度開いてください({})", pyos::error_text(&e, at)), ..Failure::default()
        })?;
        log::warn(START, &format!("作業用DBが壊れていたので脇へよけ、空の作業用DBで始めます: {path} → {}({broken}) ── 送っていなかった操作は、よけたファイルに残っています", moved.display()));
        open().map_err(fail)
    }

    /// 設定・記録・配布設定・モード・権限・担当ラインを決める
    fn prepare(&self) -> Result<Opened, Failure> {
        let conf = Conf::load(&self.facts);
        self.diary.open(&conf.log_dir(), &conf.text("line"));
        let removed = self.diary.prune();
        if removed > 0 {
            log::info(START, &format!("古い記録を {removed} 件片付けました({KEEP_DAYS} 日より前・この端末の分だけ)"));
        }
        self.describe();
        self.distribute();
        let mut conf = Conf::load(&self.facts);
        if conf.log_dir() != self.diary.asked() {
            self.diary.reopen(&conf.log_dir()); // 配布設定で記録の置き場所が来た
        }
        match conf.described() {
            Ok(said) => log::info(START, &said),
            Err(said) => log::warn(START, &said),
        }
        let store = self.open_store(&conf)?;
        let db = |e: Fail| Failure { message: String::from(e), ..Failure::default() };
        let mut asked = store.get_meta("device_mode").map_err(db)?;
        let wanted = match asked.as_str() {
            "" => {
                store.set_meta("device_mode", SITE).map_err(db)?;
                asked = SITE.into();
                log::info(START, &format!("初回起動のため既定のモードを保存しました: {SITE}"));
                SITE
            }
            m if MODES.contains(&m) => m,
            m => {
                log::warn(START, &format!("保存されていたモードが不正です: {} → 現場モードで起動します", py_repr(&m.into())));
                SITE
            }
        }.to_string();
        let cache = Path::new(&self.facts.local_dir("cache")).to_path_buf();
        let master = SharedDb { path: conf.access(), cache, busy: Duration::from_millis(conf.number("busy_timeout_ms")), max_retry: conf.number("max_retry") as u32, copies: Default::default() };
        let grant = grant_for(&master, &store, &self.facts.me);
        log::info(START, &format!("アクセス権限: {}", grant.describe()));
        let (mode, notice) = Self::allowed(&grant, &wanted);
        let view_site = mode == VIEW && Self::helps_site(&grant, &store);
        if mode == SITE || view_site {
            self.line_of_table(&grant, &store, &mut conf);
        }
        let line = conf.text("line");
        let works = mode == SITE || view_site;
        self.diary.set_scene(&mode, if works { &line } else { "" });
        let helps = if view_site { format!("する(担当ライン {})", if line.is_empty() { "未設定" } else { &line }) } else { "しない".into() };
        self.diary.record(Entry { kind: "startup", what: &format!("起動: {}", mode_name(&mode)), extra: json!({
            "頼まれたモード": asked, "現場の併用": helps, "アクセス権限": grant.describe(), "共有DB": conf.shared(), "看板履歴": conf.history(), "梱包資材マスタ": conf.access(),
            "手元のSQLite": self.sqlite_path(&conf), "ログ": self.diary.path(), "Python": "使いません(日報複合ツールの exe の中)", "画面": "デスクトップ版(ポートなし)"}), ..Entry::default() });
        if works && line_info(&line).is_none() {
            log::warn(START, &format!("担当ラインが未設定/未登録です: {}", py_repr(&line.as_str().into())));
        }
        Ok(Opened { mode, line, view_site, notice })
    }

    /// 権限の無いモードは開かない。保存してあるモードは書き換えない
    fn allowed(grant: &Grant, mode: &str) -> (String, String) {
        if grant.allows(mode) {
            return (mode.into(), String::new());
        }
        let opened = grant.startup_mode(mode);
        let (was, now, reason) = (mode_name(mode), mode_name(opened), if grant.reason.is_empty() { String::new() } else { format!("\n({})", grant.reason) });
        log::warn(START, &format!("権限が無いので {mode} ではなく {opened} で開きます: {}", grant.me.label()));
        (opened.into(), format!("この端末({})には{was}の権限がないので、{now}で開きました。\n{}{reason}\n{now}のままでよければ、設定 → この端末 でモードを{now}にすると、この表示は出なくなります。",
                                grant.me.label(), grant.how_to_allow(mode)))
    }

    /// 倉庫参照で、現場のライン1つを併用するか
    fn helps_site(grant: &Grant, store: &Store) -> bool {
        let chosen = store.get_meta("device_view_site").unwrap_or_else(|e| {
            log::error(START, &format!("現場の併用を読めませんでした(倉庫参照だけで開きます)\n{}", String::from(e)));
            String::new()
        });
        match chosen.as_str() {
            "1" | "admin" if grant.allows(SITE) => true,
            "admin" => {
                log::info(START, &format!("現場モードの権限はありませんが、管理者パスワードで決めた担当ラインで併用します: {}", grant.me.label()));
                true
            }
            "1" => {
                log::warn(START, &format!("現場モードの権限が無いので、現場は併用せずに倉庫参照だけで開きます: {}", grant.me.label()));
                false
            }
            _ => false,
        }
    }

    /// 起動するたびに、担当ラインをアクセス権限の表のラインにする
    fn line_of_table(&self, grant: &Grant, store: &Store, conf: &mut Conf) {
        let (code, had) = (grant.line_at_startup().to_string(), conf.text("line"));
        if !code.is_empty() {
            if code != had {
                log::info(START, &format!("アクセス権限の表から担当ラインを {code} にします(前: {})", if had.is_empty() { "未設定" } else { &had }));
                conf.set("line", code.as_str().into());
                if let Err(why) = conf.save() {
                    log::warn(START, &format!("担当ラインを設定ファイルに保存できませんでした(この起動は {code} で動きます): {why}"));
                }
            }
            mark_line_applied(store, &code);
        }
        if let Some(said) = grant.line_note() {
            log::info(START, &format!("アクセス権限のライン: {said}"));
        }
    }

    // ---------------------------------------------------------------- 起動(待機画面を出したあと)
    fn build(self: &Arc<Self>, opened: &Opened) {
        self.mark("アプリを準備中", "prepare");
        if let Some(why) = self.remote.gate() {
            return self.mark_error(&why); // 理由を出したまま待つ
        }
        self.watch();
        let desk = match self.take_desk(opened) {
            Ok(Some(desk)) => desk,
            Ok(None) => return, // 起動の途中で閉じた
            Err(why) => return self.mark_error(&self.failed_start(&why)),
        };
        let failed = self.begin(&desk, opened).err().map(|why| {
            log::error(START, &format!("初期化に失敗しました\n{why}"));
            self.failed_start(&why)
        });
        self.diary.set_state(state_of(&desk, desk.shared().path.clone()));
        self.built.store(true, Ordering::SeqCst);
        log::info("kanban.boot_server", "待ち受けを本体へ引き継ぎました");
        log::info(START, "自動終了の見張りは立てません(--no-browser またはデスクトップ版)");
        let (line, view_site) = desk.scene();
        if opened.mode == VIEW && !view_site {
            log::info(START, &format!("このモードは状態管理には名乗りません: {}", opened.mode));
        } else {
            desk.name_as(&registered_line(&opened.mode, &line, view_site), false);
        }
        match failed {
            Some(why) => self.mark_error(&why),
            None => {
                {
                    let mut s = held(&self.stage);
                    (s.ready, s.text, s.key) = (true, "起動完了".into(), "done");
                }
                log::info("kanban.server", "準備状態: ready=True stage=起動完了");
            }
        }
    }
    fn failed_start(&self, why: &str) -> String {
        format!("初期化に失敗しました: {why}\nログを確認してください: {}", self.diary.path())
    }

    /// 手元DB の持ち主になる
    fn take_desk(&self, opened: &Opened) -> Result<Option<Arc<Desk>>, String> {
        let conf = Conf::load(&self.facts);
        let desk = Desk::open(&json!({
            "path": self.sqlite_path(&conf), "host": self.facts.host, "pc": self.facts.host, "cache": self.facts.local_dir("cache"), "mode": opened.mode, "shared": conf.shared(), "history": conf.history(),
            "busy_ms": conf.number("busy_timeout_ms"), "max_retry": conf.number("max_retry"), "import_every": conf.number("import_interval_sec"), "export_every": conf.number("export_interval_sec"),
            "line": opened.line, "view_site": opened.view_site}), Source::default())?;
        let mut slot = held(&self.desk);
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(None);
        }
        *slot = Some(desk.clone());
        Ok(Some(desk))
    }

    fn begin(&self, desk: &Arc<Desk>, opened: &Opened) -> Result<(), String> {
        let conf = Conf::load(&self.facts);
        // 取り込みより先(取り込めないときも、設定画面で接続先を直せるように)
        desk.ask("facts", &self.facts_json)?;
        let now = conf.get("import_on_startup") == true;
        if now {
            self.mark("データを取り込み中", "prepare");
        }
        desk.ask("begin", &json!({"import_now": now}))?;
        if opened.mode != VIEW || opened.view_site {
            let path = conf.access();
            if !Path::new(&path).is_file() {
                log::info(START, &format!("梱包資材マスタが見つからないので、アクセス権限の表は作りません: {path}"));
            } else {
                match desk.ask("panel", &json!({"do": "table", "path": path, "login": self.facts.me.login, "pc": self.facts.me.pc, "access": true})) {
                    Ok(done) => match (done[0] == true, done[1].as_str().unwrap_or("")) {
                        (_, "") => {}
                        (true, said) => log::info(START, &format!("アクセス権限: {said}")),
                        (false, said) => log::warn(START, &format!("アクセス権限: {said}")),
                    },
                    Err(why) => log::error(START, &format!("アクセス権限の表を用意できませんでした\n{why}")),
                }
            }
        }
        Ok(())
    }

    /// 管理者以外停止のお願いを見張る。初期化より先に立てる(失敗した PC も、お願いで止まるように)
    fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let busy = {
            let me = me.clone();
            move || me.upgrade().map_or_else(String::new, |me| me.busy())
        };
        let (left, writing, stop) = (busy.clone(), me.clone(), me);
        let mut hooks = Hooks::new(Arc::new(move || if let Some(me) = stop.upgrade() { me.stop() }), Arc::new(move || Some(Some(left()).filter(|t| !t.is_empty()).into_iter().collect())), "desktop");
        hooks.before_force = Some(Arc::new(move || {
            let mut kept = vec!["画面が開いていれば、コメントの書きかけはこの端末の下書きに置いてもらいました(次に開いたときに出ます)。".to_string()];
            if !busy().is_empty() {
                kept.insert(0, "共有DBへまだ送っていない操作は手元に残しています。次に起動したときに送ります。".into());
            }
            Some(kept)
        }));
        hooks.writing = Some(Arc::new(move || {
            let now = writing.upgrade().and_then(|me| me.desk()).is_some_and(|d| d.ask("writing", &J::Null).is_ok_and(|w| w == true));
            Some(if now { vec!["共有DBへの送信".to_string()] } else { vec![] })
        }));
        self.remote.watch(hooks, true);
    }

    /// いま止めてはいけない理由。空なら止めてよい
    pub(super) fn busy(&self) -> String {
        let Some(desk) = self.desk() else { return String::new() };
        desk.store.unsent().map_or_else(|_| String::new(), |u| u.busy_reason())
    }

    /// 「終了してよい」を外枠へ(1度だけ)
    pub(super) fn stop(&self) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            (self.setup.tell)(Said::Quit);
        }
    }

    fn wait_closed(&self, limit: Duration) -> bool {
        *self.closed.1.wait_timeout_while(held(&self.closed.0), limit, |done| !*done).unwrap_or_else(|e| e.into_inner()).0
    }

    fn enter(self: &Arc<Self>) -> Result<Opened, Failure> {
        for name in ["runtime", "logs", "pycache", "cache", "work", "backup", "data", "export"] {
            let dir = self.local.join(name);
            std::fs::create_dir_all(&dir).map_err(|e| Failure {
                message: format!("作業用フォルダを作れません: {}", pyos::error_text(&e, &dir)), hint: format!("{} に書き込めるか確かめてください。", self.local.display()), ..Failure::default()
            })?;
        }
        let last = held(&LAST).upgrade();
        if last.is_some_and(|last| !last.wait_closed(LAST_CLOSE)) {
            return Err(Failure { message: "前の看板の処理がまだ終わっていません".into(), hint: "少し待ってから、もう一度開いてください。".into(), ..Failure::default() });
        }
        let roots = home::all_roots("KANBAN_LOCAL_DIR", &self.conf.text("local_dir_name"), &self.local);
        // 自分の錠を取ってから、相手を見る(同時に開いても、少なくとも一方が相手に気づく)
        let guard = kit::runtime_locks(&roots, false).map_err(|_| kit::already_running(TITLE, false))?;
        let runtime: Vec<PathBuf> = roots.iter().map(|r| r.join("runtime")).collect();
        if let Some(running) = marks::running(&runtime, &self.conf.text("app_id")) {
            log::warn(START, &format!("ブラウザ版が動いているので、デスクトップ版は起動しません: {running}"));
            let f = kit::already_running(TITLE, true);
            return Err(Failure { message: format!("{}({running})", f.message), ..f });
        }
        *held(&self.guard) = Some(guard);
        *held(&LAST) = Arc::downgrade(self);
        self.prepare()
    }
}

/// エラーの記録に添える「その時の状態」
fn state_of(desk: &Arc<Desk>, shared: String) -> impl Fn() -> J + Send + Sync + 'static {
    let desk = Arc::downgrade(desk);
    move || {
        let mut out = json!({"接続先": shared});
        let Some(desk) = desk.upgrade() else { return out };
        match desk.store.pending_count().and_then(|n| Ok((n, desk.store.sync_failures()?.len()))) {
            Ok((waiting, failed)) => (out["未反映"], out["要確認"]) = (waiting.into(), failed.into()),
            Err(why) => out["手元のSQLite"] = format!("読めない: {}", String::from(why)).into(),
        }
        let last = desk.ask("last", &J::Null).unwrap_or_default();
        if !last["import"].is_null() {
            out["最後の取り込み"] = format!("{} {}", text(&last["import"], "finished_at"), crate::pystr::head(&text(&last["import"], "summary"), 300)).into();
        }
        if !last["export"].is_null() {
            out["最後の書き戻し"] = format!(" {}", crate::pystr::head(&text(&last, "told"), 300)).into();
        }
        out
    }
}

impl Inside for Kanban {
    fn start(self: Arc<Self>) -> Result<(), Failure> {
        *held(&self.me) = Arc::downgrade(&self);
        let opened = log::with(self.diary.sink(None), || {
            let done = self.enter().inspect_err(|f| log::error(START, &format!("起動に失敗: {} / {}", f.message, f.hint)));
            if done.is_ok() {
                log::info("kanban.bridge", "動かし方: 日報複合ツールの exe の中(Rust)");
            }
            done
        }).map_err(|f| Failure { log_dir: self.diary.folder(), ..f })?;
        let _ = self.opened.set(opened.clone());
        let me = self.clone();
        std::thread::spawn(move || log::with(me.diary.sink(None), || {
            if catch_unwind(AssertUnwindSafe(|| me.build(&opened))).is_err() {
                me.mark_error(&me.failed_start("思わぬ失敗"));
            }
        }));
        Ok(())
    }

    fn answer(&self, ask: &Ask) -> Answer {
        self.reply(ask)
    }

    fn close(&self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            self.wait_closed(LAST_CLOSE); // 2回目は、1回目が済むのを待つ
            return;
        }
        let done = catch_unwind(AssertUnwindSafe(|| log::with(self.diary.sink(None), || {
            let desk = {
                let slot = held(&self.desk);
                self.stopping.store(true, Ordering::SeqCst);
                slot.clone()
            };
            if let Some(opened) = self.opened.get() {
                log::info(START, "終了処理に入ります");
                if let Some(desk) = desk {
                    desk.close();
                }
                self.remote.leave();
                log::info(START, &format!("終了しました: mode={}(デスクトップ版)", opened.mode));
                self.diary.record(Entry { kind: "startup", what: "終了(デスクトップ版)", ..Entry::default() });
            }
            self.diary.close();
        })));
        if done.is_err() {
            self.diary.put(START, Level::Error, None, "終わりの後始末が途中で止まりました");
        }
        held(&self.guard).take();
        *held(&self.closed.0) = true;
        self.closed.1.notify_all();
    }
}
