//! 看板の持ち主(手元DB・共有DB とのやり取り・名乗り)。元: `start_app.py`・`kanban/db/sync.py` の Importer と Exporter。
//!
//! 起動の途中で、Python が手元DB を閉じてから頼んでくる。そのあと手元DB と共有DB の看板に書くのは、ここだけ

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value as J};

use super::access::Grant;
use super::board::{item_json, Ask};
use super::lines::warehouse_codes;
use super::panel;
use super::presence::{Beat, CLOSED, OPEN};
use super::settings::{self, Office};
use super::shared::SharedDb;
use super::store::{source_key, Source, Store};
use super::sync::{self, Exported, Imported};
use super::{text, NAME};
use crate::log;
use crate::pyjson::py_repr;
use crate::sqlite_toolkit::is_lock_error;

pub const SITE: &str = "site";
pub const WAREHOUSE: &str = "warehouse";
pub const VIEW: &str = "view";

const PERIODIC: &str = "dbkit.periodic";
const START: &str = "kanban.launcher";
/// 送っていないものがあるとき、共有DB が見えたかを見る間
const RETRY: Duration = Duration::from_secs(5);
/// 共有DB が変わったかを見る間
const WATCH: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(120);
/// 終わるとき、動いている取り込み・書き戻しを待つ上限
const LAST_IMPORT: Duration = Duration::from_secs(5);
const LAST_EXPORT: Duration = Duration::from_secs(20);
/// 前の版で諦めていた操作のうち、いまなら送れるもの
const REVIVE_KEY: &str = "と一致しません";
const REVIVE_TRANSIENT: [&str; 7] = ["database is locked", "database table is locked", "unable to open database file", "disk I/O error", "共有DBが見つかりません", "共有DBを開けませんでした",
    "共有DBを手元へ写せ"];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 合図(Python の `threading.Event`)
#[derive(Default)]
struct Bell(Mutex<bool>, Condvar);
impl Bell {
    fn ring(&self) {
        *lock(&self.0) = true;
        self.1.notify_all();
    }
    /// 鳴るまで、長くても `limit` 待つ。`take` なら、鳴ったことを消す
    fn wait(&self, limit: Duration, take: bool) -> bool {
        let (mut rang, _) = self.1.wait_timeout_while(lock(&self.0), limit, |r| !*r).unwrap_or_else(|e| e.into_inner());
        let was = *rang;
        if take {
            *rang = false;
        }
        was
    }
}

pub struct Desk {
    pub store: Store,
    pub mode: String,
    pub import_every: u64,
    export_every: u64,
    shared: Mutex<Arc<SharedDb>>,
    history: Mutex<Arc<SharedDb>>,
    /// 担当ラインと、倉庫参照で現場を併用するか
    scene: Mutex<(String, bool)>,
    /// 取り込みと書き戻しを同時に走らせない
    sync: Mutex<()>,
    /// 表を用意し終えた場所(コメント・看板履歴)
    ready: Mutex<(String, String)>,
    /// 起動したときの接続先
    first: Arc<SharedDb>,
    /// 設定画面の受け持ち。渡されたあとは、担当ラインと併用もここが持つ
    office: Mutex<Option<Arc<Office>>>,
    last_import: Mutex<Option<Imported>>,
    last_export: Mutex<Option<Exported>>,
    last_run: Mutex<Option<Instant>>,
    beat: Mutex<Option<Beat>>,
    /// この PC の本体の名前(名乗るときに書く)
    pc: String,
    /// 裏の仕事を立てない(試験で、1つずつ順に動かす)
    still: bool,
    import_bell: Bell,
    export_bell: Bell,
    stop: Bell,
    /// 裏の仕事の記録の書き先(開いたときのもの)
    sink: Option<log::Local>,
    closing: Mutex<()>,
    exporting: AtomicBool,
    hands: Mutex<Vec<(&'static str, JoinHandle<()>)>>,
}

impl Desk {
    /// 手元DB を開く。まだ何も始めない
    pub fn open(given: &J, source: Source) -> Result<Arc<Self>, String> {
        let ms = |key: &str| Duration::from_millis(given[key].as_u64().unwrap_or(8000));
        let retry = given["max_retry"].as_u64().unwrap_or(3) as u32;
        let store = Store::open(&text(given, "path"), &text(given, "host"), ms("busy_ms"), retry, source)?;
        let db = |key: &str| Arc::new(SharedDb { path: text(given, key), cache: Path::new(&text(given, "cache")).into(), busy: ms("busy_ms"), max_retry: retry, copies: Default::default() });
        let first = db("shared");
        Ok(Arc::new(Self {
            store, mode: text(given, "mode"), pc: text(given, "pc"), still: given["still"] == true, import_every: given["import_every"].as_u64().unwrap_or(0), export_every: given["export_every"].as_u64().unwrap_or(0),
            shared: Mutex::new(first.clone()), first, history: Mutex::new(db("history")), scene: Mutex::new((text(given, "line"), given["view_site"] == true)), sync: Mutex::default(), ready: Mutex::default(), office: Mutex::default(),
            last_import: Mutex::default(), last_export: Mutex::default(), last_run: Mutex::default(), beat: Mutex::default(), import_bell: Bell::default(), export_bell: Bell::default(),
            stop: Bell::default(), closing: Mutex::default(), sink: log::here(), exporting: AtomicBool::new(false), hands: Mutex::default(),
        }))
    }

    pub fn shared(&self) -> Arc<SharedDb> {
        lock(&self.shared).clone()
    }
    pub fn history(&self) -> Arc<SharedDb> {
        lock(&self.history).clone()
    }
    /// 起動したとき(またはあとで読み直した)アクセス権限
    pub fn grant(&self) -> Option<Arc<Grant>> {
        lock(&self.office).as_ref().map(|o| o.grant())
    }
    /// 印刷するラインと、その盤のモード
    pub fn line_to_print(&self, asked: &str, first: bool) -> Result<Option<(String, String)>, String> {
        Ask::new(self, &J::Null).to_print(asked, first)
    }
    pub fn scene(&self) -> (String, bool) {
        lock(&self.scene).clone()
    }
    pub(super) fn set_scene(&self, line: &str, view_site: bool) {
        *lock(&self.scene) = (line.into(), view_site);
    }
    /// 送る物ができた。待たずに送る
    pub fn changed(&self) {
        self.export_bell.ring();
    }

    // ---------------------------------------------------------------- 頼まれた仕事
    /// Python からの頼み。`given` の `line` `view_site` は、いまの設定
    pub fn ask(self: &Arc<Self>, what: &str, given: &J) -> Result<J, String> {
        let office = lock(&self.office).clone();
        if let Some(line) = given["line"].as_str().filter(|_| office.is_none()) {
            self.set_scene(line, given["view_site"] == true);
        }
        match what {
            "board" => Ask::new(self, given).answer(given["route"].as_str().unwrap_or("")),
            "panel" => panel::ask(given["do"].as_str().unwrap_or(""), given, &self.shared(), |line, number| Ok(self.store.has_unsent(line, number)?)),
            "facts" => {
                *lock(&self.office) = Some(Arc::new(Office::new(given, self)));
                Ok(J::Null)
            }
            "settings" => settings::answer(self, office.as_deref().ok_or("設定画面の用意がまだです")?, given),
            "store" => self.store_work(given["name"].as_str().unwrap_or(""), &given["args"]),
            "begin" => self.begin(given["import_now"] == true).map(|()| J::Null),
            "refresh" => Ok(self.refresh().json()),
            "import" => Ok(self.import_once().json()),
            "send" => Ok(exported(&self.export_once())),
            "changed" => {
                self.changed();
                Ok(J::Null)
            }
            "reconnect" => Ok(self.reconnect(&text(given, "shared"), &text(given, "history")).json()),
            "history" => {
                self.change_history(&text(given, "history"));
                Ok(J::Null)
            }
            "view_site" => {
                if given["view_site"] == true {
                    self.help_site();
                }
                Ok(J::Null)
            }
            "presence" => {
                // `moved` は「いま名乗っているものだけを変える」(担当ラインを変えたとき)
                self.name_as(&text(given, "name"), given["moved"] == true);
                Ok(J::Null)
            }
            "writing" => Ok(matches!(self.sync.try_lock(), Err(TryLockError::WouldBlock)).into()),
            "last" => {
                let import = lock(&self.last_import).as_ref().map_or(J::Null, Imported::json);
                let export = lock(&self.last_export);
                Ok(json!({"import": import, "export": export.as_ref().map(exported), "told": export.as_ref().map(told)}))
            }
            _ => Err(format!("知らない仕事です: {what}")),
        }
    }

    fn store_work(&self, name: &str, args: &J) -> Result<J, String> {
        let s = &self.store;
        let arg = |i: usize| args[i].as_str().unwrap_or("");
        Ok(match name {
            "get_meta" => s.get_meta(arg(0))?.into(),
            "set_meta" => s.set_meta(arg(0), arg(1)).map(|()| J::Null)?,
            "items" => s.items(arg(0))?.iter().map(item_json).collect::<Vec<_>>().into(),
            "imported_lines" => s.imported_lines()?.into(),
            "pending_count" => s.pending_count()?.into(),
            "pending_details" => s.pending_details()?.into(),
            "sync_failures" => s.sync_failures()?.into(),
            "discard_failed" => s.discard_failed()?.into(),
            "retry_failed" => s.retry_failed()?.into(),
            "unsent" => s.unsent()?.json(),
            "has_unsent" => s.has_unsent(arg(0), arg(1))?.into(),
            "close_comments" => s.close_comments(arg(0), arg(1)).map(|()| J::Null)?,
            "change_token" => s.change_token()?.into(),
            _ => return Err(format!("知らない仕事です: {name}")),
        })
    }

    // ---------------------------------------------------------------- 始める・終わる
    fn begin(self: &Arc<Self>, import_now: bool) -> Result<(), String> {
        let view_site = self.scene().1;
        if import_now {
            let codes = self.lines();
            let shown: Vec<J> = codes.iter().map(|c| c.as_str().into()).collect();
            log::info(START, &format!("起動時の取り込みを開始します: lines={}", if codes.is_empty() { "(全部)".into() } else { py_repr(&shown.into()) }));
            {
                let _one = lock(&self.sync);
                sync::import_all(&self.store, &self.shared(), &codes, self.mode == WAREHOUSE)?;
            }
            log::info(START, "起動時の取り込み: sqlite");
        }
        self.prepare_records(if view_site { SITE } else { &self.mode }, &self.shared());
        if self.mode != VIEW || view_site || self.store.unsent().is_ok_and(|u| u.to_shared() || u.to_history()) {
            self.start_export();
        }
        if every(self.import_every, "kanban-importer") {
            self.spawn("import", |me| {
                while !me.stopped() {
                    me.import_bell.wait(Duration::from_secs(me.import_every), true);
                    if !me.stopped() {
                        me.turn("kanban-importer", |me| drop(me.import_once()));
                    }
                }
            });
            self.spawn("watch", Self::watch);
        }
        self.spawn("beat", |me| {
            while !me.stop.wait(HEARTBEAT, false) {
                me.turn("状態管理", |me| {
                    if let Some(beat) = lock(&me.beat).as_mut() {
                        beat.write(&me.store, &me.shared(), OPEN, false);
                    }
                });
            }
        });
        Ok(())
    }
    fn spawn(self: &Arc<Self>, name: &'static str, work: impl FnOnce(&Self) + Send + 'static) {
        if self.still {
            return;
        }
        let me = self.clone();
        let hand = thread::spawn(move || match me.sink.clone() {
            Some(sink) => log::with(sink, || work(&me)),
            None => work(&me),
        });
        lock(&self.hands).push((name, hand));
    }
    /// 裏の仕事の1回。思わぬ所で止まっても、次の回は動かす
    fn turn(&self, name: &str, work: impl FnOnce(&Self)) {
        if catch_unwind(AssertUnwindSafe(|| work(self))).is_err() {
            log::error(PERIODIC, &format!("{name}: 実行中に例外が発生しました"));
        }
    }
    fn stopped(&self) -> bool {
        self.stop.wait(Duration::ZERO, false)
    }

    /// 終わる: 名乗りを下ろし、裏の仕事を止め、残りを送る。2度呼んでも1度だけ(あとの側は、済むまで待つ)
    pub fn close(&self) {
        let _one = lock(&self.closing);
        if self.stopped() {
            return;
        }
        self.stop.ring();
        if let Some(mut beat) = lock(&self.beat).take() {
            beat.write(&self.store, &self.shared(), CLOSED, true);
        }
        self.import_bell.ring();
        self.export_bell.ring();
        let started = Instant::now();
        for (name, hand) in lock(&self.hands).drain(..) {
            let limit = if name == "import" { LAST_IMPORT } else { LAST_EXPORT };
            while !hand.is_finished() && started.elapsed() < limit {
                thread::sleep(Duration::from_millis(20));
            }
        }
        self.export_once();
    }

    fn prepare_records(&self, mode: &str, shared: &SharedDb) {
        if mode == VIEW {
            return;
        }
        let history = self.history();
        for done in [sync::ensure_history(&history), sync::ensure_comments(shared)] {
            if let Err(why) = done {
                log::warn(START, &why);
            }
        }
        if history.exists() {
            if let Err(why) = sync::copy_history(shared, &history) {
                log::error(START, &format!("看板マスタの看板履歴を看板履歴.sqlite3 へ写せませんでした\n{why}"));
            }
        }
    }

    fn set_history(&self, path: &str) {
        let mut db = lock(&self.history);
        *db = Arc::new(SharedDb { path: path.into(), ..(**db).clone() });
        log::info(START, &format!("看板履歴の置き場所: {path}"));
    }

    /// 看板履歴の送り先を変える
    pub(super) fn change_history(&self, path: &str) {
        self.set_history(path);
        // 用意するのは、**起動したときの**接続先(いまの Python のまま。台帳に「疑い」として書いた)
        self.prepare_records(&self.mode, &self.first);
    }
    /// 倉庫参照で、現場の操作も受けはじめる(書き戻しを回し、記録の表を用意する)
    pub(super) fn help_site(self: &Arc<Self>) {
        self.start_export();
        self.prepare_records(SITE, &self.shared());
    }

    /// 接続先を変える。送っていないものは、前の接続先へ送ってから
    pub(super) fn reconnect(&self, path: &str, history: &str) -> Imported {
        let old = self.shared();
        if source_key(&old.path) != source_key(path) && self.store.unsent().is_ok_and(|u| u.to_shared()) {
            self.export_once();
        }
        *lock(&self.shared) = Arc::new(SharedDb { path: path.into(), copies: Default::default(), ..(*old).clone() });
        log::info(START, &format!("接続先を差し替えました: {path}"));
        self.set_history(history);
        self.prepare_records(&self.mode, &self.shared());
        self.import_once()
    }

    /// 名乗る名前を決める・変える。空なら名乗らない
    pub(super) fn name_as(&self, name: &str, moved: bool) {
        let mut beat = lock(&self.beat);
        let old = beat.as_ref().map(|b| b.line.clone());
        if old.as_deref() == Some(name) || (old.is_none() && (moved || name.is_empty())) {
            return;
        }
        let shared = self.shared();
        if let Some(mut gone) = beat.take() {
            gone.write(&self.store, &shared, CLOSED, true);
            log::info(NAME, &format!("担当ラインが変わったので名乗り直します: {} → {}", gone.line, if name.is_empty() { "(なし)" } else { name }));
        }
        if !name.is_empty() && !self.stopped() {
            let mut new = Beat::new(name, &self.pc);
            new.write(&self.store, &shared, OPEN, false);
            log::info(NAME, &format!("状態管理に名乗りました: {name} ({}) {}秒ごと", self.pc, HEARTBEAT.as_secs()));
            *beat = Some(new);
        }
    }

    // ---------------------------------------------------------------- 取り込み
    /// 取り込むライン。空なら全部
    fn lines(&self) -> Vec<String> {
        let (line, view_site) = self.scene();
        if self.mode == SITE {
            return Some(line).filter(|l| !l.is_empty()).into_iter().collect();
        }
        let mut lines: Vec<String> = warehouse_codes().map(String::from).collect();
        if self.mode == VIEW && view_site && !line.is_empty() && !lines.contains(&line) {
            lines.push(line);
        }
        lines
    }
    /// 共有DB を写し直して、取り込む
    pub fn refresh(&self) -> Imported {
        self.shared().forget();
        self.import_once()
    }
    fn import_once(&self) -> Imported {
        let done = {
            let _one = lock(&self.sync);
            sync::import_all(&self.store, &self.shared(), &self.lines(), self.mode == WAREHOUSE)
        };
        let done = done.unwrap_or_else(|why| {
            log::error(PERIODIC, &format!("kanban-importer: 実行中に例外が発生しました\n{why}"));
            let now = self.store.now().format("%Y/%m/%d %H:%M:%S").to_string();
            Imported { started: now.clone(), finished: now, ..Imported::default() }
        });
        *lock(&self.last_import) = Some(done.clone());
        done
    }
    /// 共有DB が変わったら、間隔を待たずに取り込む
    fn watch(&self) {
        let look = |path: &str| -> Option<(u64, SystemTime)> { std::fs::metadata(path).ok().and_then(|m| Some((m.len(), m.modified().ok()?))) };
        let mut path = self.shared().path.clone();
        let mut last = look(&path);
        while !self.stop.wait(WATCH, false) {
            let now = self.shared().path.clone();
            if now != path { // 接続先を変えた(取り込みは、変えた側が済ませる)
                last = look(&now);
                path = now;
                continue;
            }
            let seen = look(&path);
            if seen.is_some() && last.is_some() && seen != last {
                self.import_bell.ring();
            }
            last = seen.or(last);
        }
    }

    // ---------------------------------------------------------------- 書き戻し
    fn start_export(self: &Arc<Self>) {
        if self.exporting.swap(true, Ordering::SeqCst) || self.stopped() {
            return;
        }
        let revive = |words: &[&str], what: &str| {
            let n: i64 = words.iter().filter_map(|w| self.store.revive_failed(w).ok()).sum();
            if n > 0 {
                log::info(NAME, &format!("export: {what} {n} 件を送り直します"));
            }
        };
        revive(&[REVIVE_KEY], "管理番号の書き方が違うだけで諦めていた");
        revive(&REVIVE_TRANSIENT, "共有DBを一時的に開けない・ロック中だっただけで諦めていた");
        if every(self.export_every, "kanban-exporter") {
            self.spawn("export", |me| {
                while !me.stopped() {
                    me.export_bell.wait(Duration::from_secs(me.export_every), true);
                    if !me.stopped() {
                        me.turn("kanban-exporter", |me| drop(me.export_once()));
                    }
                }
            });
            self.spawn("retry", |me| {
                while !me.stop.wait(RETRY, false) {
                    me.retry();
                }
            });
        }
    }
    /// 送っていないものがあって、送り先が見えたら、間隔を待たずに送る
    fn retry(&self) {
        let Ok(left) = self.store.unsent() else {
            return;
        };
        let just_now = lock(&self.last_run).is_some_and(|t| t.elapsed() < RETRY);
        if !just_now && ((left.to_shared() && self.shared().exists()) || (left.to_history() && self.history().exists())) {
            self.export_bell.ring();
        }
    }
    fn export_once(&self) -> Exported {
        *lock(&self.last_run) = Some(Instant::now());
        let done = {
            let _one = lock(&self.sync);
            sync::export_pending(&self.store, &self.shared()).inspect(|_| {
                if let Err(why) = self.send_events() {
                    log::warn(NAME, &format!("出来事を看板履歴へ送れませんでした(次の周期でまた送ります): {why}"));
                }
                if let Err(why) = self.send_comments() {
                    log::warn(NAME, &format!("コメントを共有DBへ送れませんでした(次の周期でまた送ります): {why}"));
                }
            })
        };
        let _ = self.note_delivery();
        let done = done.unwrap_or_else(|why| {
            log::error(PERIODIC, &format!("kanban-exporter: 実行中に例外が発生しました\n{why}"));
            Exported { failed: 1, errors: vec![why], ..Exported::default() }
        });
        *lock(&self.last_export) = Some(done.clone());
        done
    }
    fn send_comments(&self) -> Result<(), String> {
        let db = self.shared();
        self.send(|r| &mut r.0, &db, || self.store.unsent_comment_count(true).map_err(String::from), sync::ensure_comments, || sync::export_comments(&self.store, &db))
    }
    fn send_events(&self) -> Result<(), String> {
        let db = self.history();
        self.send(|r| &mut r.1, &db, || self.store.unsent_event_count().map_err(String::from), sync::ensure_history, || sync::export_events(&self.store, &db))
    }
    /// 表を用意して送る。残ったら、表を確かめ直してもう1度だけ送る
    fn send(&self, slot: fn(&mut (String, String)) -> &mut String, db: &SharedDb, left: impl Fn() -> Result<i64, String>, ensure: fn(&SharedDb) -> Result<(), String>,
            work: impl Fn() -> Result<(), String>) -> Result<(), String> {
        if left()? == 0 {
            return Ok(());
        }
        if *slot(&mut lock(&self.ready)) != db.path && ensure(db).is_ok() {
            slot(&mut lock(&self.ready)).clone_from(&db.path);
        }
        work()?;
        if left()? != 0 {
            slot(&mut lock(&self.ready)).clear();
            if ensure(db).is_ok() {
                slot(&mut lock(&self.ready)).clone_from(&db.path);
                work()?;
            }
        }
        Ok(())
    }
    /// いつから・なぜ届いていないかを覚える(画面の帯)
    fn note_delivery(&self) -> Result<(), String> {
        let (s, now) = (&self.store, self.store.now().format("%Y/%m/%d %H:%M:%S").to_string());
        let since = s.get_meta("undelivered_since")?;
        if s.pending_count()? != 0 || s.unsent_comment_count(false)? != 0 {
            if since.is_empty() {
                s.set_meta("undelivered_since", &now)?;
            }
            let error = s.dirty_sync_error()?;
            s.set_meta("undelivered_why", &if !self.shared().exists() {
                "共有DBが見えません".into()
            } else if !error.is_empty() && !is_lock_error(&error) {
                format!("共有DBへ書けませんでした: {error}")
            } else {
                "共有DBへ書けませんでした(ほかの端末が使っている・ロック)".into()
            })?;
        } else if !since.is_empty() {
            s.set_meta("undelivered_since", "")?;
            s.set_meta("undelivered_why", "")?;
        }
        let events = s.get_meta("undelivered_events_since")?;
        if (s.unsent_event_count()? != 0) == events.is_empty() {
            s.set_meta("undelivered_events_since", if events.is_empty() { &now } else { "" })?;
        }
        Ok(())
    }
}

/// 自動で動かす間隔があるか
fn every(seconds: u64, name: &str) -> bool {
    log::info(PERIODIC, &if seconds == 0 { format!("{name}: 間隔が0以下のため自動実行は無効です") } else { format!("{name}: 開始 (間隔={seconds}秒)") });
    seconds > 0
}

/// 記録に添える、書き戻しの結果(Python の `str(ExportResult)`)
fn told(r: &Exported) -> String {
    format!(
        "ExportResult(attempted={}, succeeded={}, failed={}, skipped_reason={}, errors={}, conflicts={})",
        r.attempted, r.succeeded, r.failed, py_repr(&r.skipped.as_str().into()), py_repr(&json!(r.errors)), r.conflicts
    )
}

fn exported(r: &Exported) -> J {
    json!({"attempted": r.attempted, "succeeded": r.succeeded, "failed": r.failed, "skipped_reason": r.skipped, "errors": r.errors, "conflicts": r.conflicts})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書き戻しの結果は_見本と同じ字で記録に残る() {
        let r = Exported { attempted: 3, succeeded: 1, failed: 1, skipped: "it's".into(), errors: vec!["L/1: 'だめ'".into(), "二".into()], conflicts: 1 };
        assert_eq!(told(&r), r#"ExportResult(attempted=3, succeeded=1, failed=1, skipped_reason="it's", errors=["L/1: 'だめ'", '二'], conflicts=1)"#);
    }
}
