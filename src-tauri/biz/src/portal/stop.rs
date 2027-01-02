//! 管理者以外停止(入口の側): だれが出せるか・見張り。元: `portal/stop_mode.py`

use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::shared::{self, Cells, Places};
use crate::access_rights::tokens;
use crate::log;
use crate::pyjson::{py_str, text_or_empty};
use crate::pyos::file_name;
use crate::pystr::fold;
use crate::remote_stop::Refused;
use crate::remote_stop::Hooks;
use crate::remote_stop::{Clock, Desk};

pub const LOG: &str = "portal.remote_stop";
pub const ACCESS_TABLE: &str = "アクセス権限";
const ADMINISTRATOR: &str = "administrator";
const LOGIN: [&str; 11] = ["ログインid", "ログイン名", "ログオンid", "ユーザーid", "ユーザー名", "ユーザid", "ユーザ名", "userid", "username", "login", "loginid"];
const PC: [&str; 9] = ["pc名", "pc", "コンピュータ名", "コンピューター名", "端末名", "端末", "computername", "hostname", "pcname"];
const OFF: [&str; 10] = ["0", "false", "no", "off", "いいえ", "無効", "×", "✕", "x", "n"];
const CACHE_SEC: f64 = 30.0;

/// アクセス権限の表の、使う列
pub struct Columns<'a> {
    pub login: Option<&'a str>,
    pub pc: Option<&'a str>,
    pub rights: Option<&'a str>,
    valid: Option<&'a str>,
}

fn cell(v: Option<&J>) -> String {
    v.filter(|v| !v.is_null()).map_or_else(String::new, |v| fold(&py_str(v)))
}

/// `領域\名前` は、名前だけでも合う
fn same(value: &str, mine: &str) -> bool {
    let mine = fold(mine);
    let tail = |t: &str| t.rsplit('\\').next().unwrap_or("").to_string();
    !mine.is_empty() && (value == mine || tail(value) == tail(&mine))
}

impl<'a> Columns<'a> {
    pub fn of(names: &'a [String]) -> Self {
        let find = |known: &[&str]| names.iter().map(String::as_str).find(|n| known.contains(&fold(n).as_str()));
        Self { login: find(&LOGIN), pc: find(&PC), rights: find(&["権限"]), valid: find(&["有効"]) }
    }

    pub fn valid(&self, row: &Cells) -> bool {
        self.valid.is_none_or(|c| !OFF.contains(&cell(row.get(c)).as_str()))
    }

    /// この端末の行か。ログインID と PC名 の両方が空の行は、だれの行にもならない
    pub fn mine(&self, row: &Cells, pc: &str, login: &str) -> bool {
        let (l, p) = (cell(self.login.and_then(|c| row.get(c))), cell(self.pc.and_then(|c| row.get(c))));
        self.valid(row) && !(l.is_empty() && p.is_empty()) && (l.is_empty() || same(&l, login)) && (p.is_empty() || same(&p, pc))
    }
}

/// 列の名前と行
pub type Table = (Vec<String>, Vec<Cells>);

/// アクセス権限の表。無ければ `None`
pub fn access_table(conn: &Connection) -> Result<Option<Table>, String> {
    let Some(table) = shared::tables(conn)?.into_iter().find(|t| fold(t) == fold(ACCESS_TABLE)) else { return Ok(None) };
    let (names, rows) = shared::whole(conn, &format!("SELECT * FROM {}", shared::quote(&table)))?;
    Ok(Some((names, rows.iter().map(shared::to_cells).collect())))
}

pub struct Gate {
    pub remote: Arc<Desk>,
    places: Arc<Places>,
    clock: Clock,
    /// (確かめた時, Administrator か, そうでない理由)
    seen: Mutex<Option<(f64, bool, String)>>,
}

impl Gate {
    pub fn new(remote: Arc<Desk>, places: Arc<Places>, clock: Clock) -> Self {
        Self { remote, places, clock, seen: Mutex::default() }
    }

    /// この端末が Administrator か。違うなら理由
    fn administrator(&self) -> Result<(), String> {
        let (pc, login) = self.remote.identity();
        let open = self.places.path().and_then(|path| Ok((shared::connect(&path, true)?, path)));
        let (conn, path) = open.map_err(|e| format!("共有DBを読めないので、アクセス権限を確かめられません: {}", e.text))?;
        let (names, rows) = access_table(&conn).map_err(|why| format!("アクセス権限の表を読めません: {why}"))?
            .ok_or_else(|| format!("共有DB({})に「{ACCESS_TABLE}」の表がありません", file_name(&path)))?;
        let at = Columns::of(&names);
        let found = at.rights.filter(|_| at.login.is_some() || at.pc.is_some()).is_some_and(|rights| {
            rows.iter().filter(|r| at.mine(r, &pc, &login)).any(|r| tokens(&r.get(rights).map_or_else(String::new, text_or_empty)).iter().any(|t| fold(t) == ADMINISTRATOR))
        });
        if found {
            return Ok(());
        }
        Err(format!("この端末({pc} / {login})のアクセス権限に Administrator がありません(共有DBの「{ACCESS_TABLE}」の表の、ログインID・PC名がこの端末の行の「権限」)"))
    }

    pub fn issue(&self, password_ok: bool, reason: &str) -> Result<String, Refused> {
        self.remote.issue(password_ok, password_ok && self.administrator().is_ok(), reason)
    }

    pub fn clear(&self, password_ok: bool) -> Result<String, Refused> {
        self.remote.clear(password_ok, password_ok && self.administrator().is_ok())
    }

    pub fn state(&self) -> J {
        let now = (self.clock.awake)();
        let mut seen = self.seen.lock().unwrap();
        if seen.as_ref().is_none_or(|s| now - s.0 > CACHE_SEC) {
            let why = self.administrator().err();
            *seen = Some((now, why.is_none(), why.unwrap_or_default()));
        }
        let (_, admin, why) = seen.clone().unwrap_or_default();
        drop(seen);
        let mut view = self.remote.overview(admin).to_json();
        (view["administrator"], view["administrator_why"]) = (json!(admin), json!(why));
        view
    }

    /// 見張りを立てる。`close` は、全部を閉じる
    pub fn watch(&self, close: Arc<dyn Fn() + Send + Sync>, desktop: bool) {
        let asked = |remote: &Arc<Desk>| {
            let remote = remote.clone();
            move || remote.watcher().map_or_else(String::new, |w| w.request_id())
        };
        let (left, hold, force, writing) = (self.remote.clone(), self.remote.clone(), self.remote.clone(), self.remote.clone());
        let (id, id2, id3, id4) = (asked(&self.remote), asked(&self.remote), asked(&self.remote), asked(&self.remote));
        let some = |id: String| Some(id).filter(|i| !i.is_empty());
        let stop = Arc::new(move || {
            log::warn(LOG, &format!("管理者以外停止: 日報複合ツールを閉じます({})", if desktop { "デスクトップ版" } else { "ブラウザ版" }));
            close();
        });
        let mut hooks = Hooks::new(stop, Arc::new(move || Some(some(id()).map_or_else(Vec::new, |id| left.hosted_left(&id).1))), if desktop { "desktop" } else { "browser" });
        hooks.hold = Some(Arc::new(move || Some(some(id2()).is_some_and(|id| hold.hosted_left(&id).0))));
        hooks.force_ok = Some(Arc::new(move || Some(!some(id3()).is_some_and(|id| force.hosted_keep_failed(&id)))));
        hooks.writing = Some(Arc::new(move || Some(some(id4()).map_or_else(Vec::new, |id| writing.hosted_writing(&id)))));
        hooks.extra_sec = self.remote.host_extra();
        self.remote.watch(hooks, true);
    }
}
