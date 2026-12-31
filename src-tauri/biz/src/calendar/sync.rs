//! 共有との同期(元: `calendar_app/sync/autosync.py` と `sync_service.py`)。
//!
//! 送る → 送り残しが無ければ取り込む。同期は同時に1つだけ。動いているあいだに頼まれたら、終わってからもう1回

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::importer::{import_source, import_table, Fail};
use super::local::Local;
use super::outbox::{write_back, HISTORY};
use super::store::{get_meta, now_string, set_meta, DATA, MEMBERS};
use super::{access, deletes, notices, records::DATE_KEY, rules, terminals, total_pending};
use crate::calendar_source_db::{connect, is_lock_error, stamp, Stamp};
use crate::inspection::out::random_below;
use crate::log;
use crate::sqlite_toolkit::error_text;

const NAME: &str = "sync_service";
pub const BUSY_LABEL: &str = "取り込み元との同期";
pub const NOW_WAIT: Duration = Duration::from_secs(60);
const REFIND: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    Synced,
    Pending,
    Offline,
    #[default]
    Disabled,
}

impl State {
    pub fn key(self) -> &'static str {
        match self {
            State::Synced => "synced",
            State::Pending => "pending",
            State::Offline => "offline",
            State::Disabled => "disabled",
        }
    }
    fn label(self) -> &'static str {
        match self {
            State::Synced => "同期済み",
            State::Pending => "送信待ち",
            State::Offline => "取り込み元へ送れません",
            State::Disabled => "参照パスが未設定",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub state: State,
    pub pending: i64,
    pub sent_at: String,
    pub received_at: String,
    pub message: String,
}

impl Status {
    pub fn describe(&self) -> String {
        match self.state {
            State::Synced if !self.received_at.is_empty() => format!("同期済み ({})", self.received_at),
            State::Pending => format!("送信待ち {} 件", self.pending),
            State::Offline => {
                let base = if self.pending > 0 { format!("未送信 {} 件", self.pending) } else { "取り込み元へ接続できません".into() };
                if self.message.is_empty() { base } else { format!("{base} / {}", self.message) }
            }
            other => other.label().into(),
        }
    }
}

/// 送り先と、その覚え
struct Auto {
    source: PathBuf,
    master: Option<PathBuf>,
    /// アクセス権限の表を確かめたか・マスタを最後に取り込んだときの目印
    seen: Mutex<(bool, Option<Stamp>)>,
}

/// 送れなかった理由。`Later` は知っている失敗(次の回にやり直す)
enum Stop {
    Later(String),
    Unexpected(String),
}
impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Self::Unexpected(error_text(&e))
    }
}

impl Auto {
    fn send(&self, conn: &Connection, local: &Local) -> Result<(), Stop> {
        let source = connect(&self.source, false).map_err(|e| Stop::Later(e.to_string()))?;
        let mut errors = Vec::new();
        let done = (|| -> rusqlite::Result<()> {
            deletes::forward(conn, &source, DATA, &mut errors)?;
            let sent = rules::send(conn, &source)?;
            errors.extend(sent.errors);
            notices::remember(conn, &sent.skipped)?;
            write_back(conn, &source, &HISTORY, &mut errors)?;
            Ok(())
        })();
        terminals::report(&source, local, conn, false);
        done?;
        if !errors.is_empty() {
            return Err(Stop::Later(errors.join("; ")));
        }
        Ok(set_meta(conn, "last_sent_at", &now_string())?)
    }

    fn receive(&self, conn: &Connection, local: &Local) -> Result<(), Fail> {
        if total_pending(conn)? > 0 {
            return Ok(());
        }
        match import_source(conn, &self.source, false) {
            Err(Fail::Pending(_)) => return Ok(()),
            // 登録と重なっただけ。次の回に取り込む
            Err(Fail::Local { text, operational: true }) if is_lock_error(&text) => return Ok(()),
            other => other?,
        };
        self.receive_master(conn, local);
        Ok(set_meta(conn, "last_received_at", &now_string())?)
    }

    /// 班員名簿とアクセス権限。マスタが変わったときだけ
    fn receive_master(&self, conn: &Connection, local: &Local) {
        let Some(master) = self.master.as_ref().filter(|m| **m != self.source) else {
            return;
        };
        let mut held = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut now = stamp(master).ok();
        if now.is_some() && now == held.1 {
            return;
        }
        let members = import_table(conn, master, MEMBERS);
        let wrote = !held.0;
        let rights = (|| -> Result<(), String> {
            if wrote {
                connect(master, false).and_then(|m| access::ensure_table(&m)).map_err(|e| e.to_string())?;
                held.0 = true;
            }
            import_table(conn, master, access::TABLE).map_err(|e| e.to_string())?;
            access::enforce(conn, local).map(|_| ())
        })();
        if members.is_ok() && rights.is_ok() {
            if wrote {
                now = stamp(master).ok();
            }
            held.1 = now;
        }
    }

    fn once(&self, local: &Local, receive: bool) -> Result<Status, String> {
        let text = |e: rusqlite::Error| error_text(&e);
        let conn = local.connect().map_err(text)?;
        let offline = |message: String| Ok(Status { state: State::Offline, message, pending: total_pending(&conn).map_err(text)?, ..Status::default() });
        match self.send(&conn, local) {
            Ok(()) => {}
            Err(Stop::Later(why)) => return offline(why),
            Err(Stop::Unexpected(why)) => return Err(why),
        }
        if receive {
            if let Err(e) = self.receive(&conn, local) {
                return offline(format!("取り込みに失敗: {e}"));
            }
        }
        let pending = total_pending(&conn).map_err(text)?;
        Ok(Status {
            state: if pending > 0 { State::Pending } else { State::Synced },
            pending,
            sent_at: get_meta(&conn, "last_sent_at").map_err(text)?,
            received_at: get_meta(&conn, "last_received_at").map_err(text)?,
            message: String::new(),
        })
    }
}

#[derive(Default)]
struct Held {
    running: bool,
    /// 動いているあいだに頼まれた(値は、取り込みもするか)
    rerun: Option<bool>,
    status: Status,
    auto: Option<Arc<Auto>>,
    /// 置き場所を読めなかった理由
    unreadable: String,
    path: String,
    folder: String,
    refound: Option<Instant>,
    offline_since: Option<Instant>,
    /// 定期の同期を始めたか・いま起きるか・もう終わるか
    started: bool,
    wake: bool,
    stop: bool,
}

pub struct Service {
    local: Arc<Local>,
    held: Mutex<Held>,
    changed: Condvar,
    /// 頼まれても自分では動かさない(試験で、1つずつ進める)
    by_hand: bool,
}

impl Service {
    pub fn new(local: Arc<Local>, by_hand: bool) -> Arc<Self> {
        let me = Arc::new(Self { local, held: Mutex::default(), changed: Condvar::new(), by_hand });
        me.find();
        me
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 置き場所の設定が変わった
    pub fn reload(&self) {
        self.find();
        self.held().wake = true;
        self.changed.notify_all();
    }

    fn find(&self) -> bool {
        let found = self.local.folder_text()
            .map_err(|e| format!("この端末の設定ファイルを読めませんでした。少しして自動でやり直します。({e})"))
            .and_then(|folder| Ok((folder, self.local.data_db().map_err(|e| e.to_string())?)));
        let (folder, found) = match found {
            Ok(v) => v,
            Err(why) => {
                log::warn(NAME, &format!("取り込み元を探せませんでした(送り先は変えません): {why}"));
                let mut held = self.held();
                held.unreadable = why;
                return held.auto.is_some();
            }
        };
        let master = found.as_ref().and_then(|_| self.local.master_db().unwrap_or_else(|e| {
            log::warn(NAME, &format!("マスタDBを探せませんでした(いまのまま): {e}"));
            self.held().auto.as_ref().and_then(|a| a.master.clone())
        }));
        let path = found.as_ref().map_or_else(String::new, |p| p.display().to_string());
        let mut held = self.held();
        held.unreadable.clear();
        let changed = path != held.path || folder != held.folder;
        if changed || !path.is_empty() {
            let shown = if path.is_empty() { format!("(見つかりません。参照パス: {})", if folder.is_empty() { "未設定" } else { &folder }) } else { path.clone() };
            log::info(NAME, &format!("同期の設定を読み直しました: {shown}"));
        }
        (held.path, held.folder) = (path, folder);
        held.auto = found.map(|source| Arc::new(Auto { source, master, seen: Mutex::default() }));
        held.auto.is_some()
    }

    /// 取り込み元の名前や場所が変わっていたら、探し直す(1分に1回まで)
    fn follow_moved(&self) {
        let Some(auto) = self.held().auto.clone() else {
            return;
        };
        if auto.source.exists() && auto.master.as_ref().is_some_and(|m| m.exists()) {
            return;
        }
        {
            let mut held = self.held();
            if held.refound.is_some_and(|at| at.elapsed() < REFIND) {
                return;
            }
            held.refound = Some(Instant::now());
        }
        match self.local.data_db().and_then(|d| Ok((d, self.local.master_db()?))) {
            Err(e) => log::info(NAME, &format!("取り込み元を探し直せませんでした(いまのまま): {e}")),
            Ok((None, _)) => {}
            Ok((Some(found), master)) if found == auto.source && master == auto.master => {}
            Ok((Some(found), master)) => {
                let shown = master.map_or_else(|| "(見つかりません)".into(), |m| m.display().to_string());
                log::info(NAME, &format!("取り込み元のファイルが変わっていたので探し直しました: {} / マスタ {shown}", found.display()));
                self.find();
            }
        }
    }

    fn ensure(&self) -> bool {
        if self.reachable() {
            return true;
        }
        self.configured() && self.find()
    }

    pub fn reachable(&self) -> bool {
        self.held().auto.is_some()
    }
    /// 取り込み元が決まっているか(いま見えなくてもよい)
    pub fn configured(&self) -> bool {
        let held = self.held();
        held.auto.is_some() || !held.folder.is_empty() || !held.unreadable.is_empty()
    }
    pub fn enabled(&self) -> bool {
        self.configured() && self.local.auto_sync()
    }
    pub fn is_busy(&self) -> bool {
        self.held().running
    }

    pub fn status(&self) -> Status {
        let pending = self.local.connect().and_then(|c| total_pending(&c)).unwrap_or_else(|e| {
            log::warn(NAME, &format!("送信待ちの件数を数えられませんでした: {}", error_text(&e)));
            0
        });
        let configured = self.configured();
        let held = self.held();
        let mut status = Status { pending, ..held.status.clone() };
        if !configured {
            status.state = State::Disabled;
        } else if held.auto.is_none() {
            status.state = State::Offline;
            status.message = if held.unreadable.is_empty() { format!("共有フォルダに取り込み元が見えません: {}", held.folder) } else { held.unreadable.clone() };
        } else if status.state != State::Offline {
            status.state = if pending > 0 { State::Pending } else { State::Synced };
        }
        status
    }

    /// `GET /api/sync` の答え
    pub fn to_json(&self, today: chrono::NaiveDate) -> J {
        let status = self.status();
        let skipped = self.local.connect().and_then(|c| notices::pending(&c)).unwrap_or_default();
        json!({
            "state": status.state.key(), "text": status.describe(), "pending": status.pending, "message": status.message,
            "busy": self.is_busy(), "configured": self.configured(), "enabled": self.enabled(), "offline": status.state == State::Offline,
            "last_received_at": status.received_at, "today": today.format(DATE_KEY).to_string(), "skipped": notices::describe(&skipped),
        })
    }

    /// 始める。もう動いていれば、終わってからもう1回と頼んで false
    fn take_turn(&self, receive: bool) -> bool {
        let mut held = self.held();
        if held.running {
            held.rerun = Some(held.rerun.unwrap_or(false) || receive);
            return false;
        }
        held.running = true;
        true
    }

    /// 裏で同期する(待たない)
    pub fn request(self: &Arc<Self>, receive: bool) {
        if self.by_hand || !self.ensure() || !self.take_turn(receive) {
            return;
        }
        let me = self.clone();
        let run = std::thread::Builder::new().name("sync-once".into()).spawn(move || me.run(receive));
        if let Err(e) = run {
            log::warn(NAME, &format!("同期を始められませんでした: {e}"));
            self.held().running = false;
        }
    }

    /// 同期して、終わるまで待つ。`wait` を過ぎても終わらない・取り込み元が無いなら false
    pub fn run_now(&self, receive: bool, wait: Duration) -> bool {
        if !self.ensure() {
            return false;
        }
        if self.take_turn(receive) {
            self.run(receive);
            return true;
        }
        self.changed.wait_timeout_while(self.held(), wait, |h| h.running).is_ok_and(|(_, late)| !late.timed_out())
    }

    fn run(&self, mut receive: bool) {
        loop {
            let trace: String = std::iter::once("s=".to_string())
                .chain((0..6).map(|_| ("ABCDEFGHJKLMNPQRSTUVWXYZ23456789".as_bytes()[random_below(32)] as char).to_string())).collect();
            self.local.logged(&trace, || self.run_one(receive));
            let mut held = self.held();
            match held.rerun.take() {
                Some(again) if !held.stop => receive = again,
                _ => {
                    held.running = false;
                    drop(held);
                    self.changed.notify_all();
                    return;
                }
            }
        }
    }

    fn run_one(&self, receive: bool) {
        let done = catch_unwind(AssertUnwindSafe(|| {
            self.follow_moved();
            let auto = self.held().auto.clone();
            auto.map(|a| a.once(&self.local, receive))
        }));
        let after = match done {
            Ok(None) => return,
            Ok(Some(Ok(status))) => status,
            Ok(Some(Err(why))) => {
                log::error(NAME, &format!("同期中に想定外のエラー: {why}"));
                Status { state: State::Offline, message: why, ..Status::default() }
            }
            Err(_) => {
                log::error(NAME, "同期中に想定外のエラー(処理が止まりました)");
                Status { state: State::Offline, message: "同期の処理が途中で止まりました".into(), ..Status::default() }
            }
        };
        let mut held = self.held();
        let before = std::mem::replace(&mut held.status, after.clone());
        let lasted = held.offline_since;
        held.offline_since = match (before.state, after.state) {
            (b, State::Offline) if b != State::Offline => Some(Instant::now()),
            (_, State::Offline) => lasted,
            _ => None,
        };
        drop(held);
        note_change(&before, &after, lasted);
    }

    /// 定期の同期を始める
    pub fn start(self: &Arc<Self>) {
        if self.by_hand || std::mem::replace(&mut self.held().started, true) {
            return;
        }
        let me = self.clone();
        let _ = std::thread::Builder::new().name("sync-loop".into()).spawn(move || {
            let local = me.local.clone();
            local.logged("-", || me.repeat());
        });
        log::info(NAME, &format!("定期同期を始めました({}秒間隔)", self.local.interval().as_secs()));
    }

    fn repeat(self: &Arc<Self>) {
        self.request(true);
        loop {
            let interval = self.local.interval();
            let held = self.changed.wait_timeout_while(self.held(), interval, |h| !h.wake && !h.stop);
            let mut held = held.map_or_else(|e| e.into_inner().0, |(h, _)| h);
            held.wake = false;
            if held.stop {
                return;
            }
            drop(held);
            if self.local.auto_sync() {
                self.request(true);
            }
        }
    }

    pub fn stop(&self) {
        self.held().stop = true;
        self.changed.notify_all();
    }

    /// 送っていない数。数えられなければ、残っているものとして 1
    pub fn unsent(&self) -> i64 {
        if !self.configured() {
            return 0;
        }
        self.local.connect().and_then(|c| total_pending(&c)).unwrap_or_else(|e| {
            log::warn(NAME, &format!("送信待ちの件数を数えられませんでした(残っているものとして扱います): {}", error_text(&e)));
            1
        })
    }

    /// 終わる前に、送れるだけ送る。残した数を手元に覚える(次につながったとき、端末設定に出す)
    pub fn send_before_exit(&self, limit: Duration) -> i64 {
        let end = Instant::now() + limit;
        let mut left = self.unsent();
        if left > 0 {
            log::info(NAME, &format!("終わる前に未送信 {left} 件を送ります"));
        }
        while left > 0 && Instant::now() < end {
            self.run_now(false, end.saturating_duration_since(Instant::now()));
            let before = std::mem::replace(&mut left, self.unsent());
            if left >= before && !self.is_busy() {
                break;
            }
        }
        if left > 0 {
            log::warn(NAME, &format!("未送信 {left} 件を残して終わります(次の起動で送ります)"));
        }
        self.remember_exit(left);
        left
    }

    fn remember_exit(&self, left: i64) {
        let done = self.local.connect().and_then(|c| {
            // 取り込み元が未設定でも、手元に残っていれば覚える
            let left = if left > 0 { left } else { total_pending(&c)? };
            let (count, at) = if left > 0 { (left.to_string(), now_string()) } else { Default::default() };
            set_meta(&c, "unsent_at_exit", &count)?;
            set_meta(&c, "unsent_exit_at", &at)
        });
        if let Err(e) = done {
            log::warn(NAME, &format!("終了時の未送信件数を覚えられませんでした: {}", error_text(&e)));
        }
    }
}

fn note_change(before: &Status, after: &Status, offline_since: Option<Instant>) {
    let (b, a) = (before.state, after.state);
    if a == b {
        return;
    }
    let head = format!("同期の状態: {} → {}", b.label(), a.label());
    if a == State::Offline {
        log::warn(NAME, &format!("{head}({})", if after.message.is_empty() { "理由なし" } else { &after.message }));
    } else if let Some(at) = offline_since.filter(|_| b == State::Offline) {
        log::info(NAME, &format!("{head}({:.0}秒ぶりに戻りました。送信待ち {}件)", at.elapsed().as_secs_f64(), after.pending));
    } else {
        log::info(NAME, &format!("{head}(送信待ち {}件)", after.pending));
    }
}
