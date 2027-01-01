//! 点検表の一覧を裏で調べ、いちばん新しいものを持つ。元: `inspection_service.py` の `InspectionService`。
//!
//! 起動したら前回の控えを先に出し、確かめるのは裏で続ける(起動を待たせない)

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::out::Out;
use super::scan::{keep_unread, scan_folder, seconds, Inventory};
use super::settings::Settings;
use crate::pyjson::dumps;
use crate::pyos::{error_text, with_suffix};
use crate::pypath::{fold, normcase};

const NAME: &str = "app.inspection";
/// 進み具合を Python(動作確認の口)へ知らせる間。サブカテゴリーごとには知らせない
const TELL_EVERY: Duration = Duration::from_millis(500);

/// 一覧・状態が変わったことを知らせる先。一覧は、画面から見えるようになる**前に**届ける
pub trait Tell: Send + Sync {
    fn status(&self, status: J);
    fn inventory(&self, inventory: Option<J>);
}

#[derive(Default)]
struct Held {
    inventory: Option<Arc<Inventory>>,
    from_cache: bool,
    state: &'static str,
    scanned: i64,
    current: String,
    message: String,
    started: Option<(f64, String)>,
    /// 検索の世代。フォルダを変えたら進める。古い世代の結果は捨てて、調べ直す
    generation: u64,
    running: bool,
    done: bool,
}

pub struct List {
    conf: Conf,
    settings: Arc<Settings>,
    cache: PathBuf,
    out: Arc<Out>,
    tell: Box<dyn Tell>,
    held: Mutex<Held>,
    finished: Condvar,
}

impl List {
    pub fn new(conf: Conf, settings: Arc<Settings>, cache: PathBuf, out: Arc<Out>, tell: Box<dyn Tell>) -> Arc<Self> {
        let held = Mutex::new(Held { state: "idle", ..Held::default() });
        Arc::new(Self { conf, settings, cache, out, tell, held, finished: Condvar::new() })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn inventory(&self) -> Option<Arc<Inventory>> {
        self.held().inventory.clone()
    }

    pub fn status(&self) -> J {
        Self::status_of(&self.held())
    }

    fn status_of(h: &Held) -> J {
        let mut out = json!({"state": h.state, "scanned": h.scanned, "current": h.current, "message": h.message,
                             "has_inventory": h.inventory.is_some(), "scanned_at": h.inventory.as_ref().map(|i| i.scanned_at),
                             "from_cache": h.from_cache});
        if let Some((at, reason)) = &h.started {
            out["started_at"] = (*at).into();
            out["reason"] = reason.as_str().into();
        }
        out
    }

    /// 一覧を替える(錠の中で呼ぶ。Python に届けてから替える)
    fn put(&self, h: &mut Held, inventory: Option<Arc<Inventory>>, from_cache: bool) {
        self.tell.inventory(inventory.as_ref().map(|i| i.to_cache()));
        h.inventory = inventory;
        h.from_cache = from_cache;
    }

    /// 前回の一覧を出しておく。フォルダの設定が変わっていれば使わない
    pub fn load_cache(&self) {
        let read = || -> Result<Option<Inventory>, String> {
            let text = match std::fs::read_to_string(&self.cache) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                other => other.map_err(|e| crate::pyos::open_text(&e, &self.cache))?,
            };
            let data = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            Inventory::from_cache(&data).map(Some).ok_or_else(|| "控えの形が違います".into())
        };
        let found = match read() {
            Ok(Some(i)) => i,
            Ok(None) => return,
            Err(why) => return self.out.warn(NAME, format!("前回の一覧の控えを読めませんでした(確認し直します): {why}")),
        };
        if normcase(&found.root) != normcase(&self.settings.effective_root()) {
            return;
        }
        let (count, at) = (found.listed_files, found.scanned_at);
        {
            let mut h = self.held();
            if h.inventory.is_none() {
                self.put(&mut h, Some(Arc::new(found)), true);
            }
        }
        let at = DateTime::from_timestamp(at as i64, 0).map_or_else(String::new, |t| t.with_timezone(&Local).format("%m/%d %H:%M").to_string());
        self.out.info(NAME, format!("前回の一覧を先に表示します({count} 件・{at} 時点)"));
    }

    /// 読めなかったフォルダがあるときは書かない(抜けた一覧で、前回の控えを潰さない)
    fn save_cache(&self, inv: &Inventory) {
        let root = normcase(&inv.root);
        if !inv.root_exists || inv.errors.iter().any(|e| normcase(&e.path) == root) {
            return;
        }
        if !inv.errors.is_empty() {
            return self.out.warn(NAME, format!("読めなかったフォルダが {} 件あるため、一覧の控えは前回のまま残します", inv.errors.len()));
        }
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.cache.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = with_suffix(&self.cache, ".tmp");
            std::fs::write(&tmp, dumps(&inv.to_cache()))?;
            std::fs::rename(&tmp, &self.cache)
        };
        if let Err(e) = write() {
            self.out.warn(NAME, format!("一覧の控えを保存できませんでした: {}", error_text(&e, &self.cache)));
        }
    }

    /// いまの一覧を捨てる(フォルダを変えたとき)。走っている検索の結果も入れさせない
    pub fn clear(&self) {
        let mut h = self.held();
        self.put(&mut h, None, false);
        h.generation += 1;
    }

    /// 裏で調べ始める。`supersede` は、走っている検索の結果を捨てさせて、いまの設定で調べ直させる
    pub fn start(self: &Arc<Self>, reason: &str, supersede: bool) -> bool {
        let mut h = self.held();
        if h.running && !supersede {
            return false;
        }
        if h.running {
            h.generation += 1;
        }
        h.done = false;
        (h.state, h.scanned) = ("scanning", 0);
        h.current.clear();
        h.message.clear();
        h.started = Some((seconds(SystemTime::now()), reason.into()));
        self.tell.status(Self::status_of(&h));
        if !h.running {
            h.running = true;
            let me = self.clone();
            std::thread::spawn(move || me.work());
        }
        true
    }

    /// 検索が終わるまで待つ
    pub fn wait(&self, limit: Duration) {
        let _ = self.finished.wait_timeout_while(self.held(), limit, |h| !h.done);
    }

    fn work(self: Arc<Self>) {
        // **終わってよいかは錠の中で決める。** 終わる直前にフォルダが変わったら、もう1回調べる
        loop {
            let generation = self.held().generation;
            let me = &self;
            let once = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| me.once(generation)));
            let ended = once.unwrap_or_else(|_| {
                self.out.event("scan", "ng", json!({"code": "SCAN_FAILED", "message": "フォルダ検索でエラーが発生しました",
                                                    "folder": self.settings.effective_root()}));
                let mut h = self.held();
                if generation == h.generation {
                    h.state = "error";
                    h.message = "フォルダ検索でエラーが発生しました".into();
                    self.tell.status(Self::status_of(&h));
                }
                true
            });
            let mut h = self.held();
            if ended && generation == h.generation {
                h.running = false;
                h.done = true;
                self.finished.notify_all();
                return;
            }
        }
    }

    /// 1回調べる。古くなって捨てたら偽
    fn once(&self, generation: u64) -> bool {
        let root = self.settings.effective_root();
        self.out.info(NAME, format!("フォルダ検索開始: {root}"));
        let mut told = Instant::now();
        let found = scan_folder(&root, &self.conf.extensions, self.conf.require_name_prefix, |scanned, current| {
            let mut h = self.held();
            if generation == h.generation {
                h.scanned = scanned;
                h.current = current.into();
                if told.elapsed() >= TELL_EVERY {
                    told = Instant::now();
                    self.tell.status(Self::status_of(&h));
                }
            }
        });
        let (shown, reason) = {
            let mut h = self.held();
            // 前のフォルダの一覧を入れない
            if generation != h.generation || fold(&root) != fold(&self.settings.effective_root()) {
                drop(h);
                self.out.info(NAME, format!("フォルダが変わったので、前のフォルダ({root})の検索結果を捨てて調べ直します"));
                return false;
            }
            let shown = Arc::new(keep_unread(&found, h.inventory.as_deref()));
            self.put(&mut h, Some(shown.clone()), false);
            h.scanned = found.total_files;
            h.current.clear();
            self.save_cache(&found);
            (shown, h.started.as_ref().map_or_else(String::new, |s| s.1.clone()))
        };
        self.record(&root, &reason, &found, &shown);
        // 記録を書いてから「終わった」を出す
        let mut h = self.held();
        if generation == h.generation {
            h.state = "done";
            self.tell.status(Self::status_of(&h));
        }
        true
    }

    fn record(&self, root: &str, reason: &str, found: &Inventory, shown: &Inventory) {
        if !shown.notice.is_empty() {
            self.out.warn(NAME, format!("{}: {root}", shown.notice));
        }
        let looked = format!("見に行ったフォルダ: {root}");
        if !found.root_exists && found.unreadable {
            self.out.warn(NAME, format!("点検表フォルダに届きません(無いと確かめたのではない): {root}"));
            let list = if shown.kept != 0 { "前の一覧のまま出した" } else { "前の一覧が無いので、一覧は出せない" };
            return self.out.event("scan", "ng", json!({
                "code": "FOLDER_UNREADABLE", "message": "点検表フォルダを読めませんでした",
                "why": ["点検表フォルダを読めませんでした", looked, list,
                        "共有フォルダなら: ネットワーク・サーバ・権限を確かめ、少しして「再読込」"],
                "folder": root, "reason": reason, "kept": shown.kept, "elapsed_ms": found.scan_ms}));
        }
        if !found.root_exists {
            self.out.warn(NAME, format!("点検表フォルダが見つかりません: {root}"));
            return self.out.event("scan", "ng", json!({
                "code": "FOLDER_NOT_FOUND", "message": "点検表フォルダが見つかりません",
                "why": ["点検表フォルダが見つかりません", looked, "共有フォルダなら: ネットワーク・サーバ・権限・ドライブの割り当てを確かめる"],
                "folder": root, "reason": reason, "elapsed_ms": found.scan_ms}));
        }
        let bad = found.errors.len();
        let errors: Vec<J> = found.errors.iter().take(20).map(|e| json!({"path": e.path, "message": e.message})).collect();
        let (result, code, message) = match bad {
            0 => ("ok", "", String::new()),
            n => ("ng", "READ_ERRORS", format!("読めなかったフォルダ・ファイルが {n} 件")),
        };
        self.out.event("scan", result, json!({
            "code": code, "message": message, "folder": root, "reason": reason, "found": found.total_files, "listed": found.listed_files,
            "categories": found.categories.len(), "elapsed_ms": found.scan_ms, "read_errors": errors}));
        self.out.info(NAME, format!("フォルダ検索完了: 検出 {} 件 / 表示 {} 件 / カテゴリ {} / {} ms / 読取エラー {bad}",
                                    found.total_files, found.listed_files, found.categories.len(), found.scan_ms));
        for e in found.errors.iter().take(20) {
            self.out.warn(NAME, format!("フォルダ読取エラー: {} ({})", e.path, e.message));
        }
    }
}
