//! 見張り: お願いを数秒ごとに読み、止めてよくなったら止める

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{json, Value as J};

use super::{number, request, safe, span, Desk};
use crate::log;
use crate::pynum::strip;

pub const KEEP_FAILED: &str = "手元に控えを書けないため、強制では止めません(保存・終了してください)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Notice,
    Waiting,
    Stopped,
    Forced,
    Writing,
}

impl State {
    const ALL: [(State, &'static str, &'static str); 6] = [
        (State::Running, "running", "動いています"),
        (State::Notice, "notice", "お願いを受けました(まもなく止まります)"),
        (State::Waiting, "waiting", "利用者を待っています"),
        (State::Stopped, "stopped", "止まりました"),
        (State::Forced, "forced", "強制で止めました"),
        (State::Writing, "writing", "共有へ書いている最中なので、終わるのを待っています"),
    ];

    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, n, _)| *n == name).map(|(s, ..)| *s)
    }

    fn row(self) -> &'static (State, &'static str, &'static str) {
        Self::ALL.iter().find(|(s, ..)| *s == self).unwrap_or(&Self::ALL[0])
    }

    pub fn name(self) -> &'static str {
        self.row().1
    }

    pub fn label(self) -> &'static str {
        self.row().2
    }

    pub fn finished(self) -> bool {
        matches!(self, State::Stopped | State::Forced)
    }
}

type Names = Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync>;
type Ask = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// 見張る側(ツール)が渡すもの。`None` は「確かめられなかった」
#[derive(Clone)]
pub struct Hooks {
    /// 止める
    pub stop: Arc<dyn Fn() + Send + Sync>,
    /// 保存していない入力・実行中の処理
    pub left: Names,
    /// まだ止めない(入口が、中のツールを待つ)
    pub hold: Option<Ask>,
    /// 強制で止める前に、手元に残すもの
    pub before_force: Option<Names>,
    /// 共有へ書いている最中のもの
    pub writing: Option<Names>,
    /// 利用者が自分で終えるときに、手元に残すもの
    pub on_leave: Option<Names>,
    /// 強制で止めてよいか
    pub force_ok: Option<Ask>,
    /// 止める処理を呼んでも終わらないときの、最後の手段
    pub exit: Option<Arc<dyn Fn() + Send + Sync>>,
    pub kind: String,
    pub extra_sec: f64,
    /// 止める前に、画面が打ちかけを置く間を取る
    pub flush: bool,
}

impl Hooks {
    pub fn new(stop: Arc<dyn Fn() + Send + Sync>, left: Names, kind: &str) -> Self {
        Self { stop, left, hold: None, before_force: None, writing: None, on_leave: None, force_ok: None, exit: None, kind: kind.into(), extra_sec: 0.0, flush: true }
    }
}

struct Now {
    state: State,
    detail: String,
    left: Vec<String>,
    writing: Vec<String>,
    request: Option<J>,
    deadline: f64,
    notice_until: f64,
    decided: bool,
    stop_at: f64,
    stopping: bool,
    stop_called: bool,
    kept: Vec<String>,
    last_beat: Option<f64>,
    beat_failing: bool,
    keep_warned: bool,
}

pub struct Watcher {
    desk: Arc<Desk>,
    hooks: Hooks,
    pc: String,
    login: String,
    started_at: f64,
    now: Mutex<Now>,
    /// (終わる, 起こした)
    bell: (Mutex<(bool, bool)>, Condvar),
}

/// 別のスレッドで呼び、`limit` 秒だけ待つ(数える処理が固まっても、見張りは止まらない)
fn limited<T: Send + 'static>(f: Arc<dyn Fn() -> Option<T> + Send + Sync>, limit: f64) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let sink = log::here();
    std::thread::spawn(move || {
        let run = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f())).ok().flatten();
        let _ = tx.send(match sink { Some(s) => log::with(s, run), None => run() });
    });
    rx.recv_timeout(Duration::from_secs_f64(limit.max(0.0))).ok().flatten()
}

fn filled(names: Vec<String>) -> Vec<String> {
    names.into_iter().filter(|t| !strip(t).is_empty()).collect()
}

impl Watcher {
    pub fn new(desk: &Arc<Desk>, hooks: Hooks) -> Arc<Self> {
        let (pc, login) = desk.identity();
        Arc::new(Self {
            desk: desk.clone(), hooks, pc, login, started_at: desk.wall(),
            now: Mutex::new(Now {
                state: State::Running, detail: String::new(), left: vec![], writing: vec![], request: None, deadline: 0.0, notice_until: 0.0,
                decided: false, stop_at: 0.0, stopping: false, stop_called: false, kept: vec![], last_beat: None, beat_failing: false, keep_warned: false,
            }),
            bell: Default::default(),
        })
    }

    fn clock(&self) -> f64 {
        (self.desk.clock.awake)()
    }

    fn hosted(&self) -> bool {
        self.desk.setup.hosted
    }

    pub fn presence_path(&self) -> Result<std::path::PathBuf, String> {
        let s = &self.desk.setup;
        Ok(self.desk.presence_dir()?.join(format!("{}__{}__{}__{}.json", safe(&self.pc), safe(&self.login), safe(&s.app_id), s.pid)))
    }

    pub fn local_path(&self) -> std::path::PathBuf {
        let s = &self.desk.setup;
        self.desk.local_status_dir().join(format!("{}-{}.json", safe(&s.app_id), s.pid))
    }

    /// 共有へ「動いています」を書く(ふだんは1分に1回)
    fn beat(&self, n: &mut Now, force: bool) {
        let at = self.clock();
        if !force && n.last_beat.is_some_and(|last| at - last < self.desk.times.beat) {
            return;
        }
        let Ok(target) = self.presence_path() else { return };
        if !self.desk.shared_root().is_ok_and(|r| r.is_dir()) {
            return;
        }
        n.last_beat = Some(at);
        let s = &self.desk.setup;
        let id = n.request.as_ref().map_or_else(|| json!(""), |r| r["id"].clone());
        let data = json!({"pc": self.pc, "login": self.login, "pid": s.pid, "app": s.app, "app_id": s.app_id, "kind": self.hooks.kind, "hosted": s.hosted,
                          "version": s.version, "started_at": self.started_at, "beat_at": self.desk.wall(), "state": n.state.name(), "detail": n.detail, "request_id": id});
        let ok = self.desk.write_json(&target, &data, !n.beat_failing);
        if !ok && !n.beat_failing {
            self.desk.warn(&format!("管理者以外停止の知らせを共有に書けません(書けるようになるまで記録しません): {}", target.display()));
        } else if ok && n.beat_failing {
            self.desk.info("管理者以外停止の知らせを共有に書けるようになりました");
        }
        n.beat_failing = !ok;
    }

    /// 中のツールの答え(入口が読む)
    fn write_local(&self, n: &Now) {
        if !self.hosted() {
            return;
        }
        let s = &self.desk.setup;
        let data = match &n.request {
            None => json!({"app": s.app, "app_id": s.app_id, "pid": s.pid, "request_id": "", "state": "running", "left": [], "ready": false, "beat_at": self.desk.wall()}),
            Some(r) => json!({"app": s.app, "app_id": s.app_id, "pid": s.pid, "request_id": r["id"], "state": n.state.name(), "left": n.left,
                              "ready": n.decided, "writing": n.writing, "beat_at": self.desk.wall()}),
        };
        self.desk.write_json(&self.local_path(), &data, false);
    }

    /// このツールが終わる
    pub fn leave(&self) {
        *self.bell.0.lock().unwrap() = (true, true);
        self.bell.1.notify_all();
        let mut n = self.now.lock().unwrap();
        if self.hosted() {
            let _ = std::fs::remove_file(self.local_path());
        }
        if n.state.finished() {
            return self.beat(&mut n, true);
        }
        if n.request.is_some() {
            let kept = self.hooks.on_leave.as_ref().and_then(|f| f()).unwrap_or_default();
            n.state = State::Stopped;
            n.detail = "利用者が終了しました".into();
            if !kept.is_empty() {
                n.detail += &format!("(手元に置きました: {})", kept.join("、"));
            }
            return self.beat(&mut n, true);
        }
        drop(n);
        if let Ok(path) = self.presence_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn start(self: &Arc<Self>) {
        let (me, sink) = (self.clone(), log::here());
        let _ = std::thread::Builder::new().name("remote-stop".into()).spawn(move || match sink {
            Some(s) => log::with(s, || me.run()),
            None => me.run(),
        });
    }

    fn run(&self) {
        loop {
            self.tick();
            let wait = {
                let n = self.now.lock().unwrap();
                if n.stopping {
                    return;
                }
                let poll = self.desk.times.poll;
                if n.decided && n.stop_at != 0.0 { (n.stop_at - self.clock()).min(poll).max(0.05) } else { poll }
            };
            let bell = self.bell.0.lock().unwrap();
            let (mut bell, _) = self.bell.1.wait_timeout_while(bell, Duration::from_secs_f64(wait), |b| !b.1).unwrap();
            if bell.0 {
                return;
            }
            bell.1 = false;
        }
    }

    /// 画面が打ちかけを置き終えた
    pub fn hurry(&self) {
        {
            let mut n = self.now.lock().unwrap();
            if n.decided && !self.hosted() && !n.stopping {
                n.stop_at = n.stop_at.min(self.clock());
            }
        }
        self.bell.0.lock().unwrap().1 = true;
        self.bell.1.notify_all();
    }

    pub fn tick(&self) {
        let stop_now = {
            let mut n = self.now.lock().unwrap();
            self.step(&mut n);
            let stop = n.stopping && !n.stop_called;
            n.stop_called |= stop;
            stop
        };
        if !stop_now {
            return;
        }
        if let Some(exit) = self.hooks.exit.clone().filter(|_| !self.hosted()) {
            let limit = self.desk.times.hard_exit;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs_f64(limit));
                exit();
            });
        }
        (self.hooks.stop)();
    }

    fn step(&self, n: &mut Now) {
        if n.stopping {
            return;
        }
        let (at, t) = (self.clock(), &self.desk.times);
        let read = match self.desk.read_request(true) {
            Ok(req) => {
                self.desk.remember(req.as_ref());
                req
            }
            Err(why) => {
                log::debug(self.desk.setup.log, &format!("管理者以外停止のお願いを読めません(前の判断のまま): {why}"));
                n.request.clone()
            }
        };
        let Some(req) = read.filter(|r| !self.desk.exempt(&self.pc, r)) else {
            if n.request.take().is_some() {
                self.desk.info("管理者以外停止のお願いが取り下げられました。止めずに続けます");
                self.desk.user_note("管理者が停止のお願いを取り下げました。そのまま使えます");
            }
            (n.state, n.detail, n.left) = (State::Running, String::new(), vec![]);
            (n.decided, n.stop_at, n.kept, n.writing) = (false, 0.0, vec![], vec![]);
            self.write_local(n);
            return self.beat(n, false);
        };
        if n.request.as_ref().is_none_or(|old| old["id"] != req["id"]) {
            (n.deadline, n.notice_until) = (at + self.grace_of(&req), at + t.notice);
            (n.decided, n.stop_at, n.kept) = (false, 0.0, vec![]);
            self.desk.warn(&format!("管理者以外停止のお願いを受けました: {}", request::describe(&req)));
            n.request = Some(req);
        }
        if n.decided {
            if at < n.stop_at {
                return self.write_local(n);
            }
            if self.hosted() {
                self.desk.warn("管理者以外停止: 日報複合ツールが閉じないので、自分で止まります");
            }
            return self.go(n);
        }
        n.left = self.left();
        let holding = self.hooks.hold.as_ref().is_some_and(|f| limited(f.clone(), t.call_limit).unwrap_or(false));
        if n.left.is_empty() && !holding && (at >= n.notice_until || n.state == State::Waiting) {
            return self.decide(n, State::Stopped, "保存していない入力・実行中の処理が無いので止めました".into(), at);
        }
        n.writing.clear();
        let end = n.deadline + self.hooks.extra_sec;
        if at >= end {
            let writing = self.hooks.writing.as_ref().and_then(|f| limited(f.clone(), t.call_limit)).map(filled).unwrap_or_default();
            if !writing.is_empty() && at < end + t.writing {
                let (note, names) = (State::Writing.label(), writing.join("、"));
                if n.state != State::Writing {
                    self.desk.warn(&format!("管理者以外停止: {note}({names})"));
                }
                (n.writing, n.state, n.detail) = (writing, State::Writing, format!("{note}({names})"));
                self.write_local(n);
                return self.beat(n, true);
            }
            if self.can_force(n) {
                let grace = n.request.as_ref().map_or(t.grace, |r| self.grace_of(r));
                let mut detail = format!("{}たっても止まらないので強制で止めました", span(grace));
                if !n.left.is_empty() {
                    detail += &format!("(残っていたもの: {})", n.left.join("、"));
                }
                return self.decide(n, State::Forced, detail, at);
            }
        }
        n.state = if n.left.is_empty() { State::Notice } else { State::Waiting };
        n.detail = n.left.join("、");
        self.write_local(n);
        self.beat(n, true);
    }

    /// 手で置いたお願いの長さが短くても、いつもの長さより早くは強制しない
    fn grace_of(&self, req: &J) -> f64 {
        let usual = self.desk.times.grace;
        number(req.get("grace_sec"), usual).max(usual)
    }

    fn left(&self) -> Vec<String> {
        let mut names = limited(self.hooks.left.clone(), self.desk.times.call_limit).map(filled).unwrap_or_else(|| vec!["残っているものを確かめられません".into()]);
        for item in self.desk.screen_left().into_iter().chain(self.desk.test_left()) {
            if !names.contains(&item) {
                names.push(item);
            }
        }
        names
    }

    fn can_force(&self, n: &mut Now) -> bool {
        if self.hooks.force_ok.as_ref().is_some_and(|f| limited(f.clone(), self.desk.times.call_limit) == Some(false)) {
            return false;
        }
        let Some(before) = &self.hooks.before_force else {
            n.kept.clear();
            return true;
        };
        let kept = limited(before.clone(), self.desk.times.call_limit).unwrap_or_else(|| vec!["(手元に置いたものを確かめられませんでした)".into()]);
        if self.desk.save_keep(&n.left, &kept, n.request.as_ref()) {
            n.kept = kept;
            return true;
        }
        n.left.push(KEEP_FAILED.into());
        if !n.keep_warned {
            n.keep_warned = true;
            self.desk.warn(&format!("管理者以外停止: {KEEP_FAILED}"));
        }
        false
    }

    pub(super) fn keep_for_force(&self) -> String {
        let mut n = self.now.lock().unwrap();
        if n.request.is_none() || n.decided || self.can_force(&mut n) { String::new() } else { KEEP_FAILED.into() }
    }

    fn decide(&self, n: &mut Now, state: State, detail: String, at: f64) {
        (n.state, n.detail, n.decided) = (state, detail, true);
        if state == State::Forced && !n.kept.is_empty() {
            n.detail += &format!("。手元に置きました: {}", n.kept.join("、"));
        }
        n.stop_at = at;
        if self.hosted() {
            n.stop_at += self.desk.times.orphan;
            n.detail += "(日報複合ツールが閉じます)";
        } else if self.hooks.flush {
            n.stop_at += self.desk.times.flush;
        }
        self.desk.warn(&format!("管理者以外停止: {}", n.detail));
        self.write_local(n);
        self.beat(n, true);
        if at >= n.stop_at {
            self.go(n);
        }
    }

    fn go(&self, n: &mut Now) {
        n.stopping = true;
        self.beat(n, true);
    }

    /// いまの様子(試験と、入口の画面)
    pub fn state(&self) -> (State, String) {
        let n = self.now.lock().unwrap();
        (n.state, n.detail.clone())
    }

    /// いま受けているお願いの番号(無ければ空)
    pub fn request_id(&self) -> String {
        self.now.lock().unwrap().request.as_ref().map_or_else(String::new, |r| crate::pyjson::text_or_empty(&r["id"]))
    }

    /// 画面の帯に出すもの
    pub fn screen_state(&self) -> Option<J> {
        let n = self.now.lock().unwrap();
        let req = n.request.as_ref()?;
        let end = n.deadline + self.hooks.extra_sec;
        let ms = |sec: f64| (sec * 1000.0) as i64;
        Some(json!({"id": req["id"], "text": request::describe(req), "by": request::who(req), "reason": request::why(req), "deadline_ms": ms(end), "now_ms": ms(self.clock()),
                    "left": if n.decided { &[][..] } else { &n.left[..] }, "state": n.state.name(), "label": n.state.label(), "detail": n.detail, "stopping": n.decided,
                    "hosted": self.hosted(), "writing": n.writing, "writing_until_ms": ms(end + self.desk.times.writing)}))
    }
}
