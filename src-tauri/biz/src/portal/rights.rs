//! タブ表示権限の手元の写し(共有が切れても、前に読めた中身で決める)。元: `portal/rights_store.py`

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{json, Value as J};

use super::catalog::{Catalog, Me};
use super::rules::{self, Decision, Rule, Table};
use super::settings::{replace_json, Values};
use super::shared::{self, Places};
use super::{Kept, Stop, Work};
use crate::log;
use crate::pyjson::{dumps_indent, text_or_empty};
use crate::pyjson_read::{decode, loads};
use crate::pyos;
use crate::pypath::confirmed_missing;
use crate::remote_stop::Clock;

const NAME: &str = "portal.rights";
const RECHECK_SEC: f64 = 30.0;
const OK: &str = "ok";
const MISSING: &str = "missing";
const NEVER: &str = "never";

/// 読み直しの結果
#[derive(Debug, Clone)]
pub struct Synced {
    reached: bool,
    changed: bool,
    state: String,
    message: String,
    pub error: String,
}

impl Synced {
    pub fn to_json(&self) -> J {
        json!({"reached": self.reached, "changed": self.changed, "state": self.state, "message": self.message, "error": self.error})
    }
}

/// いま決めるのに使う中身
pub struct Snapshot {
    pub state: String,
    pub rules: Vec<Rule>,
    pub source: String,
    pub imported_at: f64,
    pub checked_at: f64,
    pub error: String,
}

pub struct Store {
    path: PathBuf,
    places: Arc<Places>,
    clock: Clock,
    later: Arc<dyn Fn(f64, Work) + Send + Sync>,
    one: Mutex<()>,
    /// (確かめた時刻, 最後の失敗, 最後に読めた写し)
    last: Mutex<(f64, String, Option<Values>)>,
    /// 裏の読み直しの途中か
    busy: (Mutex<bool>, Condvar),
}

impl Store {
    pub fn new(path: PathBuf, places: Arc<Places>, clock: Clock, later: Arc<dyn Fn(f64, Work) + Send + Sync>) -> Arc<Self> {
        Arc::new(Self { path, places, clock, later, one: Mutex::default(), last: Mutex::default(), busy: Default::default() })
    }

    fn cache(&self) -> Values {
        let read = std::fs::read(&self.path);
        let mut last = self.last.lock().unwrap();
        let why = match read {
            Ok(bytes) => match decode(&bytes).and_then(loads) {
                Ok(J::Object(data)) => {
                    last.2 = Some(data.clone());
                    return data;
                }
                Ok(_) => String::new(),
                Err(why) => why,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if confirmed_missing(&self.path) {
                    last.2 = None;
                }
                String::new()
            }
            Err(e) => pyos::open_text(&e, &self.path),
        };
        let kept = last.2.clone().unwrap_or_default();
        drop(last);
        if !why.is_empty() {
            log::warn(NAME, &format!("タブ表示権限の手元の写しを読めません(前に読めた中身で決めます): {why}"));
        }
        kept
    }

    pub fn snapshot(&self) -> Snapshot {
        let data = self.cache();
        let text = |key: &str| data.get(key).map_or_else(String::new, text_or_empty);
        let source = text("source");
        let here = self.places.path().map_or_else(|_| source.clone(), |p| p.display().to_string());
        // 置き場所を変えたあとは、前の場所の写しでは決めない
        let other = !source.is_empty() && source != here;
        let state = if other { String::new() } else { text("state") };
        let (checked_at, error) = { let l = self.last.lock().unwrap(); (l.0, l.1.clone()) };
        Snapshot {
            rules: data.get("rows").filter(|_| state == OK).and_then(J::as_array).into_iter().flatten().filter_map(J::as_object).map(Rule::from_row).collect(),
            state: if state.is_empty() { NEVER.into() } else { state },
            imported_at: if other { 0.0 } else { data.get("imported_at").and_then(J::as_f64).unwrap_or(0.0) },
            source, checked_at, error,
        }
    }

    fn failed(&self, reached: bool, why: String) -> Synced {
        self.last.lock().unwrap().1 = why.clone();
        Synced { reached, changed: false, state: self.snapshot().state, message: String::new(), error: why }
    }

    /// 共有の表を読み直す。`force` でなければ、変わっていないときは読まない
    pub fn sync(&self, force: bool) -> Kept<Synced> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        self.last.lock().unwrap().0 = (self.clock.wall)();
        let path = match self.places.path() {
            Ok(path) => path,
            Err(e) => {
                let out = self.failed(false, e.text);
                log::warn(NAME, &format!("タブ表示権限を読み直しません(手元の写しで決めます): {}", out.error));
                return Ok(out);
            }
        };
        let shown = path.display().to_string();
        if !shared::reachable(&path) {
            let out = self.failed(false, format!("共有の DB に届きません: {shown}"));
            log::info(NAME, &format!("{}(手元の写しで決めます)", out.error));
            return Ok(out);
        }
        let held = self.cache();
        let stamp = match shared::stamp(&path) {
            Ok(stamp) => stamp,
            Err(e) => return Ok(self.failed(false, format!("共有の DB を確かめられません: {}", pyos::error_text(&e, &path)))),
        };
        let state = held.get("state").and_then(J::as_str).unwrap_or("");
        if !force && held.get("source").is_some_and(|s| *s == shown.as_str()) && held.get("stamp") == Some(&stamp) && [OK, MISSING].contains(&state) {
            self.last.lock().unwrap().1.clear();
            return Ok(Synced { reached: true, changed: false, state: state.into(), message: "変わっていません".into(), error: String::new() });
        }
        let rows = match shared::read_rows(&path) {
            Ok(rows) => rows,
            Err(e) => {
                let out = self.failed(true, e.text);
                log::warn(NAME, &format!("タブ表示権限を読めませんでした: {}", out.error));
                return Ok(out);
            }
        };
        let (state, message) = match &rows {
            None => (MISSING, "共有の DB にタブ表示権限の表がありません".to_string()),
            Some(rows) => (OK, format!("タブ表示権限を読みました({} 行)", rows.len())),
        };
        let data = json!({"source": shown, "stamp": stamp, "state": state, "imported_at": (self.clock.wall)(), "rows": rows.unwrap_or_default()});
        replace_json(&self.path, &dumps_indent(&data, 1)).map_err(Stop::Broken)?;
        {
            let mut last = self.last.lock().unwrap();
            last.1.clear();
            last.2 = data.as_object().cloned();
        }
        log::info(NAME, &format!("{message}: {shown}"));
        Ok(Synced { reached: true, changed: true, state: state.into(), message, error: String::new() })
    }

    pub fn sync_in_background(self: &Arc<Self>) {
        if std::mem::replace(&mut *self.busy.0.lock().unwrap(), true) {
            return;
        }
        let me = self.clone();
        (self.later)(0.0, Box::new(move || {
            struct Done<'a>(&'a Store);
            impl Drop for Done<'_> {
                fn drop(&mut self) {
                    *self.0.busy.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
                    self.0.busy.1.notify_all();
                }
            }
            let _done = Done(&me);
            if let Err(e) = me.sync(false) {
                log::error(NAME, &format!("タブ表示権限の読み直しで思わぬエラー: {}", e.text()));
            }
        }));
    }

    /// 一度も読めていなければ、いま読んでいる分を待つ
    pub fn wait_first(&self, limit: Duration) {
        if self.snapshot().state == NEVER {
            drop(self.busy.1.wait_timeout_while(self.busy.0.lock().unwrap(), limit, |busy| *busy));
        }
    }

    pub fn maybe_recheck(self: &Arc<Self>) {
        let at = self.last.lock().unwrap().0;
        if (self.clock.wall)() - at >= RECHECK_SEC {
            self.sync_in_background();
        }
    }

    pub fn decide(&self, me: &Me, catalog: &Catalog) -> Decision {
        let snap = self.snapshot();
        let table = match snap.state.as_str() {
            OK => Table::Ok,
            MISSING => Table::Missing,
            _ => Table::Unreadable,
        };
        rules::decide(&snap.rules, me, catalog, table)
    }
}
