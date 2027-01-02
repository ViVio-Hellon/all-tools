//! 入口の起動・要求の受け口・後始末。元: `bridge.py` と、`portal/web.py` の見張り

use std::any::Any;
use std::collections::HashMap;
use std::io::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Local;
use serde_json::json;

use super::catalog::{Catalog, Me};
use super::guide::Guide;
use super::rights::Store;
use super::settings::Settings;
use super::shared::Places;
use super::ship::Ship;
use super::stop::{Gate, LOG};
use super::World;
use crate::admin_password;
use crate::app_conf::AppConf;
use crate::http::{self, Answer, Ask};
use crate::log::{self, Level};
use crate::native::{self, Failure, Inside, Said, Setup};
use crate::pynum::strip;
use crate::pyos;
use crate::remote_stop::{self, Clock, Env, Times};
use crate::templates::Pages;
use crate::ui_memory::Memory;

const BRIDGE: &str = "portal.bridge";
const WEB: &str = "portal.web";
/// 使わなければ鍵を閉じるまで
const IDLE_LOCK_SEC: f64 = 30.0 * 60.0;
/// 管理者以外停止で全部を閉じるよう頼んだあと、入口だけでも終わるまで
const FALLBACK_SEC: f64 = 30.0;
const QUIT_SEC: f64 = 0.4;
const KEEP_DAYS: u64 = 30;
const MAX_BODY: usize = 64 << 20;

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// この端末の利用者と PC
pub fn me(env: &Env) -> Me {
    let first = |names: &[&str]| names.iter().filter_map(|n| env(n)).map(|t| strip(&t).to_string()).find(|t| !t.is_empty());
    Me { login: first(&["ALLTOOLS_LOGIN_ID", "USERNAME", "LOGNAME", "USER", "LNAME"]).or_else(pyos::user_name).unwrap_or_default(),
         pc: first(&["ALLTOOLS_PC_NAME", "COMPUTERNAME"]).unwrap_or_else(pyos::host_name) }
}

/// 大設定の鍵
pub struct Session {
    until: Mutex<f64>,
    clock: Clock,
}

impl Session {
    pub fn set(&self, open: bool) {
        *held(&self.until) = if open { (self.clock.awake)() + IDLE_LOCK_SEC } else { 0.0 };
    }

    /// 開いているか。使えば延びる
    pub fn open(&self) -> bool {
        let now = (self.clock.awake)();
        let mut until = held(&self.until);
        let open = now < *until;
        if open {
            *until = now + IDLE_LOCK_SEC;
        }
        open
    }

    pub fn peek(&self) -> bool {
        (self.clock.awake)() < *held(&self.until)
    }
}

#[derive(Default)]
struct Seen {
    /// (最後に合図が来た時, 裏に回っているか)
    seen: HashMap<String, (f64, bool)>,
    left: HashMap<String, f64>,
}

/// 画面の合図(裏に回ったかを、記録に残す)
pub struct Screens {
    now: Mutex<Seen>,
    clock: Clock,
}

impl Screens {
    pub fn beat(&self, page: &str, leaving: bool, hidden: bool) {
        let at = (self.clock.awake)();
        let mut s = held(&self.now);
        s.seen.retain(|_, (seen, hidden)| at - *seen < if *hidden { 7.0 * 86400.0 } else { 600.0 });
        s.left.retain(|_, left| at - *left < 600.0);
        if leaving && !page.is_empty() {
            log::info(WEB, "画面が閉じられました");
            s.seen.remove(page);
            s.left.insert(page.into(), at);
            return;
        }
        if hidden && s.left.contains_key(page) {
            return; // 閉じた画面から遅れて届いた「隠れます」
        }
        let back = |s: &Seen| s.seen.values().any(|v| v.1);
        let was = back(&s);
        if !page.is_empty() {
            s.left.remove(page);
            s.seen.insert(page.into(), (at, hidden));
        }
        let now = back(&s);
        if now != was {
            log::info(WEB, if now { "画面が裏に回りました。心拍が途切れても終了しません" } else { "画面が表に戻りました。心拍の見張りを再開します" });
        }
    }
}

/// 記録のファイル(`logs/portal_年月日.log`)
pub struct Diary(Mutex<Option<std::fs::File>>);

impl Diary {
    fn open(logs: &Path) -> Self {
        let path = logs.join(format!("portal_{}.log", Local::now().format("%Y%m%d")));
        let file = std::fs::File::options().append(true).create(true).open(path).ok();
        for f in std::fs::read_dir(logs).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let old = f.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(KEEP_DAYS * 86_400));
            if old && name.starts_with("portal_") && name.ends_with(".log") {
                let _ = std::fs::remove_file(f.path());
            }
        }
        Self(Mutex::new(file))
    }

    fn write(&self, name: &str, level: Level, text: &str) {
        if level == Level::Debug {
            return;
        }
        if let Some(file) = held(&self.0).as_mut() {
            let line = format!("{} {} [{name}] {text}\n", Local::now().format("%Y-%m-%d %H:%M:%S,%3f"), level.name());
            let _ = file.write_all(pyos::os_text(&line).as_bytes());
        }
    }
}

pub struct Portal {
    pub(super) setup: Setup,
    pub(super) world: World,
    pub(super) conf: AppConf,
    pub(super) local: PathBuf,
    pub(super) catalog: Arc<Catalog>,
    pub(super) settings: Arc<Settings>,
    pub(super) places: Arc<Places>,
    pub(super) rights: Arc<Store>,
    pub(super) guide: Guide,
    pub(super) ship: Ship,
    pub(super) gate: Gate,
    pub(super) memory: Memory,
    pub(super) pages: Pages,
    pub(super) session: Session,
    pub(super) screens: Screens,
    diary: Arc<Diary>,
    closed: Mutex<bool>,
    guard: Mutex<Option<Box<dyn Any + Send + Sync>>>,
}

impl Portal {
    /// `urls` は、ブラウザ版の各ツールの住所(ツールの id → 住所の JSON。窓では空)
    pub fn new(setup: Setup, urls: String) -> Arc<Self> {
        let (usual, own) = (native::env(&setup), setup.clone());
        let env: Env = Arc::new(move |name| if name == "ALLTOOLS_TOOL_URLS" { Some(urls.clone()).filter(|t| !t.is_empty()) } else { usual(name) });
        let later = |sec: f64, work: super::Work| drop(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(sec));
            work();
        }));
        Self::with(setup, World {
            env, clock: Clock::default(), later: Arc::new(later), salt: Arc::new(admin_password::salt), fresh: Arc::new(remote_stop::fresh), settle: f64::INFINITY,
            first: admin_password::FIRST.into(), export: Arc::new(move |tool| super::exports::export(&own, &tool.id, &tool.dir)),
        })
    }

    pub fn with(setup: Setup, world: World) -> Arc<Self> {
        let conf = AppConf::load(&setup.bundle.join("config").join("app.json"), &json!({
            "app_id": "nlm.all-tools", "display_name": "日報複合ツール", "version": "0.0.0", "local_dir_name": "AllTools",
            "monitoring": {"health_poll_seconds": 15, "status_poll_ms": 2000}}));
        let local = setup.alltools_local.clone();
        let data = local.join("data");
        let (env, clock) = (world.env.clone(), world.clock.clone());
        let catalog = Arc::new(Catalog::load(&setup.bundle));
        let settings = Arc::new(Settings::new(setup.alltools_settings.clone()));
        let places = Arc::new(Places { settings: settings.clone(), env: env.clone(), default_folder: setup.default_shared.clone() });
        let root = places.clone();
        let mut times = Times::read(&env("ALLTOOLS_REMOTE_STOP_TIMES").unwrap_or_default());
        times.settle = times.settle.min(world.settle);
        let remote = remote_stop::Desk::with(remote_stop::Setup {
            app: conf.text("display_name"), app_id: "portal".into(), version: conf.version(), local_root: Some(local.clone()), bundle: Some(setup.bundle.clone()), hosted: false,
            default_shared: setup.default_shared.clone(), root: Some(Arc::new(move || root.folder().map_err(|e| e.text))), log: LOG, env: env.clone(), pid: std::process::id(),
        }, times, clock.clone(), world.fresh.clone());
        let _ = std::fs::create_dir_all(local.join("logs"));
        Arc::new(Self {
            rights: Store::new(data.join("tab_rights_cache.json"), places.clone(), clock.clone(), world.later.clone()),
            guide: Guide::new(places.clone(), catalog.clone(), remote.clone(), clock.clone(), data.clone()),
            ship: Ship { root: setup.bundle.clone(), name: conf.text("display_name"), version: conf.version(), settings: settings.clone(), catalog: catalog.clone(), env, clock: clock.clone(),
                         salt: world.salt.clone(), export: world.export.clone() },
            gate: Gate::new(remote, places.clone(), clock.clone()),
            memory: Memory::new(&data, &["alltools.lastTab"], &[], ""),
            pages: Pages::new(&setup.bundle.join("portal").join("templates"), ""),
            session: Session { until: Mutex::default(), clock: clock.clone() },
            screens: Screens { now: Mutex::default(), clock },
            diary: Arc::new(Diary::open(&local.join("logs"))),
            closed: Mutex::default(), guard: Mutex::default(),
            setup, world, conf, local, catalog, settings, places,
        })
    }

    fn sink(&self) -> log::Local {
        let diary = self.diary.clone();
        Arc::new(move |name, level, text| diary.write(name, level, text))
    }

    /// 手元の領域と配布設定。起動してはいけないなら、その理由
    pub fn prepare(&self) -> Result<Option<String>, Failure> {
        for name in ["data", "logs", "pycache", "runtime", "work"] {
            pyos::make_dirs(&self.local.join(name)).map_err(|why| self.failure(format!("入口を組み立てられませんでした: {why}"), "ログを確認してください。"))?;
        }
        self.ship.apply_on_start();
        Ok(self.gate.remote.startup_block())
    }

    fn failure(&self, message: String, hint: &str) -> Failure {
        Failure { message, hint: hint.into(), log_dir: self.local.join("logs").display().to_string() }
    }

    /// 裏で、共有のタブ表示権限を読み直す
    pub fn first_sync(&self) {
        self.rights.sync_in_background();
    }

    pub(super) fn quit_soon(&self) {
        let tell = self.setup.tell.clone();
        (self.world.later)(QUIT_SEC, Box::new(move || tell(Said::Quit)));
    }
}

impl Inside for Portal {
    fn start(self: Arc<Self>) -> Result<(), Failure> {
        log::with(self.sink(), || {
            if let Some(blocked) = self.prepare()? {
                let (first, rest) = blocked.split_once('\n').unwrap_or((&blocked, ""));
                return Err(self.failure(first.into(), strip(rest)));
            }
            let (tell, later) = (self.setup.tell.clone(), self.world.later.clone());
            self.gate.watch(Arc::new(move || {
                tell(Said::RemoteStop);
                let tell = tell.clone();
                later(FALLBACK_SEC, Box::new(move || tell(Said::Quit)));
            }), self.setup.view == "desktop");
            self.first_sync();
            log::info(BRIDGE, &format!("外枠からの要求を受け付けます(ポートは使いません): 日報複合ツール {} (exe の中)", self.conf.version()));
            Ok(())
        })
    }

    fn answer(&self, ask: &Ask) -> Answer {
        if ask.body.len() > MAX_BODY {
            return http::too_large(MAX_BODY >> 20);
        }
        let looking = ask.method == "HEAD";
        let mut ask = ask.clone();
        if looking {
            ask.method = "GET".into();
        }
        let work = || catch_unwind(AssertUnwindSafe(|| self.route(&ask))).unwrap_or_else(|_| {
            log::error(BRIDGE, &format!("要求を処理できませんでした: {}", ask.path));
            http::broken()
        });
        // 試験は、自分の記録の受け口で聞く
        let mut a = if log::here().is_some() { work() } else { log::with(self.sink(), work) };
        for (k, v) in [("X-Content-Type-Options", "nosniff"), ("Content-Security-Policy", "frame-ancestors 'self'"), ("Referrer-Policy", "no-referrer")] {
            a.set(k, v);
        }
        a.set("Cache-Control", match ask.path.starts_with("/static/") {
            true if ask.arg("v").is_some_and(|v| !v.is_empty()) => "public, max-age=604800, immutable",
            true => "no-cache",
            false => "no-store",
        });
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
        log::with(self.sink(), || {
            log::info(BRIDGE, "外枠が閉じました");
            self.gate.remote.leave();
        });
        held(&self.guard).take();
    }
}
