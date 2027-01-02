//! 日報を、exe の中だけで動かす(Python を起こさない)。元: `start_app.py` `launch_guard.py`。画面の道は `doors.rs`

use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use chrono::{Local as Clock, NaiveDateTime};
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::desk::{Desk, Execute, Hooks as Asks, Now};
use super::diary::{Diary, LAUNCH};
use super::doors::Doors;
use super::rights::{identity, Rights};
use super::shift_times::ShiftTimes;
use super::sounds::{Gate, ShiftWatch};
use super::store::{Key, Store};
use super::tabs::Tabs;
use super::test_mode::TestMode;
use super::work::{decided, Work};
use crate::access_rights::Identity;
use crate::app_conf::AppConf;
use crate::awake_clock::Awake;
use crate::connection::{is_broken_db_error, set_aside_broken, OpenError};
use crate::event_log::{key_text, Record};
use crate::http::{Answer, Ask};
use crate::native::{env, kit, Failure, Inside, Said, Setup};
use crate::remote_stop::{self, Hooks};
use crate::source_db::Copier;
use crate::ui_memory::Memory;
use crate::{distribution, home, log, pyos};

const TITLE: &str = "日報管理ツール";
/// 共有へ書いている最中の名前(途中で止めない)
pub const PUSH_ACTION: &str = "共有への保存";
/// 前の回が片付くのを待つ上限
const LAST_CLOSE: Duration = Duration::from_secs(30);

/// 前の回。開き直したとき、終わるのを待つ(同じ手元DB を2つで使わない)
static LAST: Mutex<Weak<Nippou>> = Mutex::new(Weak::new());

pub(super) fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) struct Stage {
    pub ready: bool,
    pub text: String,
    pub key: &'static str,
    pub error: String,
}

pub struct Nippou {
    pub(super) setup: Setup,
    pub(super) app: AppConf,
    pub(super) conf: Arc<Conf>,
    pub(super) diary: Arc<Diary>,
    pub(super) remote: Arc<remote_stop::Desk>,
    pub(super) memory: Memory,
    pub(super) doors: Doors,
    pub(super) stage: Mutex<Stage>,
    pub(super) began: Instant,
    /// 保存のあとの流れ・マスタ・いまの時刻
    pub(super) desk: Desk,
    pub(super) me: Identity,
    pub(super) work: Mutex<Work>,
    pub(super) test: Arc<Mutex<TestMode>>,
    pub(super) rights: Rights,
    pub(super) times: ShiftTimes,
    pub(super) copier: Arc<Copier>,
    pub(super) tabs: Mutex<Tabs>,
    pub(super) awake: Arc<Awake>,
    pub(super) cues: Gate,
    /// 直の終わりの確かめを済ませた直
    pub(super) reviewed: super::graph_doors::Reviewed,
    /// GW計算の記録を書けなかったわけ(手元・共有)
    pub(super) gw_problems: Mutex<[String; 2]>,
    /// VC計算マスタを、ほかの画面が直した回数
    pub(super) vc_edits: std::sync::atomic::AtomicI64,
    pub(super) shifts: ShiftWatch,
    /// 前の直のお知らせを、もう見せた直
    pub(super) told: Mutex<BTreeSet<Key>>,
    /// 書く仕事は1つずつ
    pub(super) writing: Mutex<()>,
    /// 裏の仕事も、その場でする(試験)
    at_once: bool,
    stopping: AtomicBool,
    /// 終わり始めたか・終わり切ったか
    closing: AtomicBool,
    closed: (Mutex<bool>, Condvar),
    guard: Mutex<Option<kit::RuntimeLocks>>,
    pub(super) own: Mutex<Weak<Nippou>>,
}

impl Nippou {
    pub fn new(setup: Setup) -> Arc<Self> {
        let (awake, began) = (Arc::new(Awake::default()), Instant::now());
        let asleep = awake.clone();
        Self::made(setup, awake, began, Box::new(move || Now { at: Clock::now().naive_local(), mono: began.elapsed().as_secs_f64(), awake: asleep.now() }))
    }

    /// 試験のため: 時刻と Access への書き方を渡し、準備の済んだ所から始める
    #[doc(hidden)]
    pub fn ready_at(setup: Setup, now: Box<dyn Fn() -> Now + Send + Sync>, execute: Execute) -> Arc<Self> {
        let mut me = Self::made(setup, Arc::default(), Instant::now(), now);
        if let Some(me) = Arc::get_mut(&mut me) {
            me.desk.execute = execute;
            me.at_once = true;
        }
        if let Err(why) = Store::make(&me.conf.sqlite_path()) {
            me.mark_error(&why.to_string());
        }
        held(&me.stage).ready = true;
        me
    }
    /// 試験のため: 合言葉なしで管理者モードを替える
    #[doc(hidden)]
    pub fn set_admin(&self, on: bool) {
        held(&self.work).admin = on;
    }
    /// 試験のため: 裏で書いている記録を、書き終えるまで待つ
    #[doc(hidden)]
    pub fn settle(&self) {
        self.diary.flush(std::time::Duration::from_secs(5));
    }
    /// 試験のため: 起動のときと同じに、アクセス権限を読む
    #[doc(hidden)]
    pub fn read_rights(&self) {
        self.rights.apply(&self.conf, &self.copier, &self.me, &mut held(&self.work));
    }
    /// 部品の印・版の書き方・版
    #[doc(hidden)]
    pub fn names(&self) -> (String, String, String) {
        (self.doors.stamp.clone(), self.app.version_label(), self.app.version())
    }

    fn gather(setup: &Setup) -> (AppConf, PathBuf, Conf) {
        let config = kit::from_env("NIPPOU_APP_CONFIG", setup.dir.join("config").join("app.json"));
        let app = AppConf::load(&config, &json!({
            "app_id": "nlm.nippou-tool", "display_name": TITLE, "version": "0.0.0", "monitor_level": 1, "local_dir_name": "NippouTool",
            "server": {"host": "127.0.0.1", "port": 8733, "port_retry": 3}, "monitoring": {"health_poll_seconds": 15, "job_poll_ms": 300}}));
        let local = home::local_root("NIPPOU_LOCAL_DIR", &app.text("local_dir_name"));
        let own_home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default();
        let conf = Conf::new(&setup.dir, &local, &PathBuf::from(own_home), env(setup));
        (app, local, conf)
    }

    /// 大設定の「まとめて書き出す」
    pub fn export_usual(setup: &Setup) -> Result<crate::distribution::Written, crate::distribution::Refused> {
        let (app, _, conf) = Self::gather(setup);
        let (now, version) = (chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), app.version());
        let me = crate::distribution::Terminal { settings: &conf.user, sounds: Default::default(), sound_dir: PathBuf::new(), pc: &pyos::host_name(), version: &version, now: &now };
        crate::distribution::export_usual(&conf.dist, &me)
    }

    fn made(setup: Setup, awake: Arc<Awake>, began: Instant, now: Box<dyn Fn() -> Now + Send + Sync>) -> Arc<Self> {
        super::vc::restart();
        let (app, local, conf) = Self::gather(&setup);
        let (env, conf) = (env(&setup), Arc::new(conf));
        let remote = remote_stop::Desk::new(remote_stop::Setup {
            app: "日報".into(), app_id: "nippou".into(), version: app.version(), local_root: Some(local.clone()), bundle: Some(setup.bundle.clone()), hosted: true,
            default_shared: setup.default_shared.clone(), root: None, log: LAUNCH, env, pid: std::process::id(),
        });
        let (me, copier, test) = (identity(), super::copier(&local.join("cache").join("source")), Arc::<Mutex<TestMode>>::default());
        let mode = test.clone();
        let desk = Desk::new(conf.clone(), copier.clone(), &me.pc, Asks { now, testing: Box::new(move || held(&mode).active) });
        Arc::new(Self {
            at_once: false,
            diary: Diary::new(conf.clone(), &app.version()),
            remote,
            memory: Memory::new(&local.join("data"), &["nippou.theme", "nippou.skin", "nippou.review.view", "nippou.entry.kept", "vc-calculator.coil.theme", "vc-calculator.coil.shape"], &[], "nippou.theme_default"),
            doors: Doors::new(&setup.dir, &app.version()),
            stage: Mutex::new(Stage { ready: false, text: "実行環境を確認中".into(), key: "env", error: String::new() }),
            began, me,
            work: Mutex::new(Work::from_settings(&conf)),
            desk, test,
            rights: Rights::default(),
            times: ShiftTimes::default(),
            copier,
            tabs: Mutex::default(),
            awake,
            cues: Gate::default(),
            reviewed: Default::default(),
            gw_problems: Mutex::default(),
            vc_edits: Default::default(),
            shifts: ShiftWatch::default(),
            told: Mutex::default(),
            writing: Mutex::new(()),
            stopping: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            closed: Default::default(),
            guard: Mutex::new(None),
            own: Mutex::new(Weak::new()),
            setup, app, conf,
        })
    }

    pub(super) fn now(&self) -> NaiveDateTime {
        self.desk.now().at
    }
    pub(super) fn is_ready(&self) -> bool {
        held(&self.stage).ready
    }
    fn mark(&self, text: &str, key: &'static str) {
        let mut s = held(&self.stage);
        (s.text, s.key) = (text.into(), key);
    }
    fn mark_error(&self, message: &str) {
        held(&self.stage).error = message.into();
        log::error("nippou.launch.server", &format!("起動エラー: {message}"));
    }
    fn note(&self, message: &str) {
        self.diary.note(message, json!({"label": "起動"}), &Record::new());
    }

    /// 出来事に添える、いまの作業。ほかが使っている最中なら `None`
    fn scene(&self) -> Option<Record> {
        let work = self.work.try_lock().ok()?;
        let mut out = Record::new();
        out.insert("line".into(), work.line.clone().into());
        out.insert("admin".into(), work.admin.into());
        let (r, a) = (&work.recall, &work.anchor);
        if r.active {
            out.insert("recall".into(), true.into());
            out.insert("key".into(), key_text(true, &r.date, &r.line, &r.shift, &r.page.into()).into());
        } else if a.filled() {
            out.insert("key".into(), key_text(false, &a.date, &a.line, &a.shift, &J::Null).into());
        }
        Some(out)
    }

    // ---------------------------------------------------------------- 起動(受け付ける前)
    fn enter(self: &Arc<Self>) -> Result<(), Failure> {
        let c = &self.app;
        kit::ensure_dirs(&self.conf.local, &["runtime", "logs", "pycache", "cache", "work", "backup", "data"])?;
        self.diary.open_launch();
        for problem in [&c.load_error, &kit::version_problem(&c.version(), "1.0.0")] {
            if !problem.is_empty() {
                log::warn(LAUNCH, problem);
            }
        }
        log::info(LAUNCH, &"=".repeat(60));
        log::info(LAUNCH, &format!("起動: pid={}", std::process::id()));
        log::info(LAUNCH, "動かし方: 日報複合ツールの exe の中(Rust)");
        log::info(LAUNCH, &format!("アプリ本体: {}", self.setup.dir.display()));
        log::info(LAUNCH, &format!("ローカル領域: {}", self.conf.local.display()));
        log::info(LAUNCH, &format!("版: {}", c.version()));
        let last = held(&LAST).upgrade();
        if last.is_some_and(|last| !last.wait_closed(LAST_CLOSE)) {
            return Err(Failure { message: "前の日報の処理がまだ終わっていません".into(), hint: "少し待ってから、もう一度開いてください。".into(), ..Failure::default() });
        }
        let guard = kit::runtime_locks(&home::all_roots("NIPPOU_LOCAL_DIR", &c.text("local_dir_name"), &self.conf.local), true).map_err(|browser| {
            if browser {
                log::warn(LAUNCH, "ブラウザ版が動いているので、デスクトップ版は起動しません");
            }
            kit::already_running(TITLE, browser)
        })?;
        *held(&self.guard) = Some(guard);
        *held(&LAST) = Arc::downgrade(self);
        log::info(LAUNCH, &format!("待機画面まで {:.2}秒(デスクトップ版)", self.began.elapsed().as_secs_f64()));
        Ok(())
    }

    // ---------------------------------------------------------------- 起動(待機画面を出したあと)
    fn build(self: &Arc<Self>) {
        if let Some(why) = self.remote.gate() {
            return self.mark_error(&why); // 理由を出したまま待つ
        }
        self.mark("アプリを準備中", "prepare");
        self.watch();
        self.mark("接続を確認中", "connect");
        self.diary.open();
        self.note(&format!("起動しました(版 {})", self.app.version()));
        let path = self.conf.sqlite_path();
        let store = match self.open_first() {
            Ok(store) => store,
            Err(why) => {
                log::error(LAUNCH, &format!("初期化に失敗しました\n{why}"));
                self.mark_error(&format!("ローカルDBを用意できませんでした: {why}"));
                self.diary.record("error", "", self.now(), json!({"message": format!("起動の途中で止まりました: ローカルDBを用意できませんでした({why})"), "label": "起動", "cause": why}), &Record::new());
                return;
            }
        };
        log::info(LAUNCH, &format!("ローカルDBを確認しました: {}", path.display()));
        let steps: [(&str, &dyn Fn()); 4] = [
            ("配布設定を確認中", &|| self.distribute()),
            ("直の時間を読み込み中", &|| {
                if let Err(why) = self.times.reload(&self.conf, &self.copier, &store, self.now()) {
                    log::error(LAUNCH, &format!("直の時間の読み込みで予期しないエラー(起動は続けます)\n{why}"));
                }
            }),
            ("アクセス権限を確認中", &|| {
                let mut work = held(&self.work);
                work.adopt_stored(&self.conf); // 配布設定でラインが来たとき
                self.rights.apply(&self.conf, &self.copier, &self.me, &mut work);
            }),
            ("控え(LocalBackup)を確認中", &|| {
                if let Err(why) = self.look_at_backup() {
                    log::error(LAUNCH, &format!("控え(LocalBackup)の確認で予期しないエラー(起動は続けます)\n{why}"));
                }
            }),
        ];
        for (text, step) in steps {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            self.mark(text, "connect");
            if catch_unwind(AssertUnwindSafe(step)).is_err() {
                log::error(LAUNCH, &format!("{text}に、予期しないエラー(起動は続けます)"));
            }
        }
        let (mono, wall) = crate::awake_clock::clocks();
        self.awake.start(mono, wall);
        {
            let mut s = held(&self.stage);
            (s.ready, s.text, s.key) = (true, "起動完了".into(), "done");
        }
        log::info(LAUNCH, &format!("起動完了まで {:.2}秒", self.began.elapsed().as_secs_f64()));
    }

    /// 手元DB を開き、表を揃える。壊れていれば脇へよけて、空から始める
    fn open_first(&self) -> Result<Store, String> {
        let path = self.conf.sqlite_path();
        let broken = match Store::make(&path) {
            Ok(store) => return Ok(store),
            Err(OpenError::Sqlite(e)) if is_broken_db_error(&e) => OpenError::Sqlite(e).to_string(),
            Err(e) => return Err(e.to_string()),
        };
        let moved = set_aside_broken(&path).map_err(|e| format!("作業用DBが壊れています({broken})。脇へよけることもできませんでした: {} ── ほかに開いている日報の画面・プログラムを閉じてから、もう一度開いてください({})", path.display(), pyos::error_text(&e, &path)))?;
        log::warn(LAUNCH, &format!("作業用DBが壊れていたので脇へよけ、空の作業用DBで始めます: {} → {}({broken})", path.display(), moved.display()));
        self.note(&format!("作業用DBが壊れていたので脇へよけました({broken})。空の作業用DBで始めます。よけたファイル: {}", moved.display()));
        Store::make(&path).map_err(|e| e.to_string())
    }

    /// 控えの新しいページを手元へ、写し残しを控えへ、書けなかった集計CSV をもう一度
    fn look_at_backup(&self) -> Result<(), String> {
        let line = held(&self.work).terminal_line.clone();
        if decided(&self.conf) {
            let got = self.desk.pull(&line)?;
            if got.pulled > 0 || got.adopted > 0 {
                log::info(LAUNCH, &got.message());
            }
        }
        self.desk.flush(false, None)?;
        for note in self.desk.retry_owed()? {
            log::info(LAUNCH, &format!("集計CSV: {note}"));
        }
        Ok(())
    }

    /// 配布設定のうち、この端末で決めていない項目だけを当てる
    fn distribute(&self) {
        log::info(LAUNCH, &distribution::describe(&self.conf.dist));
        let done = distribution::apply_on_start(&self.conf.dist, &self.conf.user, &self.now().format("%Y-%m-%d %H:%M").to_string());
        if !done.error.is_empty() {
            log::warn(LAUNCH, &done.as_text());
        } else if !(done.applied.is_empty() && done.kept.is_empty()) {
            log::info(LAUNCH, &done.as_text());
        }
    }

    /// 管理者以外停止のお願いを見張る
    fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let labels = {
            let me = me.clone();
            move || me.upgrade().map_or_else(Vec::new, |me| me.desk.running.labels())
        };
        let (left, writing) = (labels.clone(), labels.clone());
        let mut hooks = Hooks::new(Arc::new(move || if let Some(me) = me.upgrade() { me.stop() }), Arc::new(move || Some(left())), "desktop");
        hooks.before_force = Some(Arc::new(move || {
            let mut kept = vec!["画面が開いていれば、止める前に打ちかけ(入力中の行)を手元の作業用DBへ置いてもらいました。日報入力で確かめてください。".to_string()];
            let now = labels();
            if !now.is_empty() {
                kept.push(format!("途中で止めた処理({})は、もう一度行ってください(共有へ保存は、まだ送っていないページを手元に残しているので、続きから送ります)。", now.join("、")));
            }
            Some(kept)
        }));
        hooks.writing = Some(Arc::new(move || Some(writing().into_iter().filter(|name| name == PUSH_ACTION).collect())));
        self.remote.watch(hooks, true);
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
    /// 控えへ写す(答えを返したあと)
    pub(super) fn back_up_soon(&self) {
        if self.at_once { self.desk.flush_soon() } else { self.aside(|me| me.desk.flush_soon()) }
    }
    /// 裏で進める仕事
    pub(super) fn aside(&self, work: impl FnOnce(&Arc<Nippou>) + Send + 'static) {
        if let Some(me) = held(&self.own).upgrade() {
            std::thread::spawn(move || log::with(me.diary.sink(Record::new()), || work(&me)));
        }
    }
}

impl Inside for Nippou {
    fn start(self: Arc<Self>) -> Result<(), Failure> {
        *held(&self.own) = Arc::downgrade(&self);
        let me = Arc::downgrade(&self);
        self.diary.set_scene(move || me.upgrade()?.scene());
        log::with(self.diary.sink(Record::new()), || self.enter().inspect_err(|f| log::error(LAUNCH, &format!("起動に失敗: {} / {}", f.message, f.hint))))
            .map_err(|f| Failure { log_dir: self.diary.folder(), ..f })?;
        self.aside(|me| {
            if catch_unwind(AssertUnwindSafe(|| me.build())).is_err() {
                me.mark_error("アプリを組み立てられませんでした: 思わぬ失敗");
            }
        });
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
        self.stopping.store(true, Ordering::SeqCst);
        let done = catch_unwind(AssertUnwindSafe(|| log::with(self.diary.sink(Record::new()), || {
            drop(held(&self.writing)); // 書いている最中なら、済むのを待つ
            self.remote.leave();
            if held(&self.guard).is_some() {
                log::info(LAUNCH, "終了しました(デスクトップ版)");
            }
            self.diary.flush(Duration::from_secs(2));
        })));
        if done.is_err() {
            self.diary.plain(LAUNCH, log::Level::Error, "終わりの後始末が途中で止まりました");
        }
        held(&self.guard).take();
        *held(&self.closed.0) = true;
        self.closed.1.notify_all();
    }
}
