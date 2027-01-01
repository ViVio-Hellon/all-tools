//! 看板の手元DB(元: `kanban/db/store.py`)。
//!
//! 手元DB は「共有DB の写し」と「まだ送れていない操作」の置き場所。表の形は Python と1字も変えない
//! (`store.sql` は Python の `schema.sql` の写し。見本の試験が、違いを見つける)

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{Duration as Days, NaiveDateTime};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::lines::*;
use super::models::{Changes, KanbanItem, Refused};
use super::{comments, events, keys};
use crate::inspection::out::random_below;
use crate::log;
use crate::pyjson::dumps;
use crate::pynum::{py_int, strip, Value};
use crate::pystr::{casefold, head};
use crate::sqlite_toolkit::{error_text, is_lock_error, run, select, Row};

const NAME: &str = "kanban";
const SCHEMA: &str = include_str!("store.sql");
const SCHEMA_VERSION: &str = "6";
const STAMP: &str = "%Y/%m/%d %H:%M:%S";

/// 前の回のやり取りを、コメント何件ぶん見せるか
pub const THREAD_HISTORY: usize = 30;
pub const COMMENT: &str = "コメント";
const CLOSE: &str = "片付け";
const CONFIRM: &str = "確認";
const READ: &str = "既読";

/// 何度か失敗した操作は諦めて「要確認」に出す
pub const MAX_SYNC_ATTEMPTS: i64 = 5;
/// 前の版の不具合で止まっていた操作の印
const URI_AUTHORITY_FAILURE: &str = "invalid uri authority";
/// 送っていない出来事を、終わる前に待つ時間
const EVENT_WAIT_HOURS: i64 = 24;
const REV_SEQ: &str = "rev_seq";
const SYNC_GEN: &str = "sync_gen";
pub const DATA_SOURCE: &str = "data_source";
const DROPPED: &str = "dropped_notices";
const DROPPED_KEEP: usize = 20;

/// 看板の状態の欄(ボタンで変わる)
pub const STATES: [&str; 7] = ["want", "unwant", "ordered_at", "shipped", "confirmed_at", "hold", "hold_at"];
/// 論理名と、共有DB の列の名前
pub const COLUMNS: [(&str, &str); 11] = [
    ("mgmt_no", COL_KEY), ("material", COL_MATERIAL), ("size", COL_SIZE), ("want", COL_WANT), ("unwant", COL_UNWANT), ("ordered_at", COL_ORDERED_AT),
    ("shipped", COL_SHIPPED), ("confirmed_at", COL_CONFIRMED_AT), ("permanent", COL_PERMANENT), ("hold", COL_HOLD), ("hold_at", COL_HOLD_AT)];
const ITEM: &str = "line, mgmt_no, material, size, want, unwant, ordered_at, shipped, confirmed_at, permanent, hold, hold_at, row_order, rev, updated_at, updated_by";
/// 取り込みで入れ直す欄
const INCOMING: [&str; 10] = ["material", "size", "want", "unwant", "ordered_at", "shipped", "confirmed_at", "permanent", "hold", "hold_at"];
/// 前の版の手元DB に足す列
const ADDED: [(&str, &str, &str); 9] = [
    ("kanban_item", "dirty_columns", "TEXT NOT NULL DEFAULT ''"), ("kanban_item", "hold", "TEXT NOT NULL DEFAULT ''"),
    ("kanban_item", "hold_at", "TEXT NOT NULL DEFAULT ''"), ("kanban_item", "synced_gen", "INTEGER NOT NULL DEFAULT 0"),
    ("kanban_item", "dirty_base", "TEXT NOT NULL DEFAULT ''"), ("line_status", "remote_status", "TEXT NOT NULL DEFAULT ''"),
    ("line_status", "remote_stamp", "TEXT NOT NULL DEFAULT ''"), ("line_status", "remote_host", "TEXT NOT NULL DEFAULT ''"),
    ("line_status", "seen_at", "TEXT NOT NULL DEFAULT ''")];
const CLEAN: &str = "dirty = 0, dirty_columns = '', dirty_base = '', sync_attempts = 0, sync_error = ''";

/// いまの回のコメント(番号でも時刻でも、最後の片付けより後なら)
const OPEN_COMMENT: &str = "c.kind = 'コメント' AND ( \
c.id > COALESCE((SELECT MAX(x.id) FROM kanban_comment x WHERE x.line = c.line AND x.mgmt_no = c.mgmt_no AND x.kind = '片付け'), 0) \
 OR c.at > COALESCE((SELECT MAX(x.at) FROM kanban_comment x WHERE x.line = c.line AND x.mgmt_no = c.mgmt_no AND x.kind = '片付け'), ''))";
/// 同じ側のどこかの端末で開いた
const READ_BY_SIDE: &str = "EXISTS (SELECT 1 FROM kanban_comment m WHERE m.kind = '既読' AND m.side = ? AND m.line = c.line AND m.mgmt_no = c.mgmt_no \
 AND instr(' ' || m.body || ' ', ' ' || c.uid || ' ') > 0)";
const ADD_COMMENT: &str = "INSERT INTO kanban_comment(uid, at, line, mgmt_no, kind, side, host, body) VALUES(?,?,?,?,?,?,?,?)";
const ADD_EVENT: &str = "INSERT INTO kanban_event(uid, at, line, mgmt_no, kind, material, size, ordered_at, host) VALUES(?,?,?,?,?,?,?,?,?)";
const PUT_META: &str = "INSERT INTO meta(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value";

#[derive(Debug)]
pub enum Fail {
    /// 別の端末が先に変えていた
    Conflict(String),
    /// 業務の決まりで断る
    Refused(Refused),
    /// 手元DB が混み合っている
    Locked(String),
    Sql(rusqlite::Error),
}
impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Conflict(t) | Self::Locked(t) => f.write_str(t),
            Self::Refused(r) => r.fmt(f),
            Self::Sql(e) => f.write_str(&error_text(e)),
        }
    }
}
impl From<Fail> for String {
    fn from(e: Fail) -> String {
        e.to_string()
    }
}
pub type Done<T> = Result<T, Fail>;

/// 時計と、重ならない番号(試験で差し替える)
#[derive(Clone)]
pub struct Source {
    pub now: Arc<dyn Fn() -> NaiveDateTime + Send + Sync>,
    pub uid: Arc<dyn Fn() -> String + Send + Sync>,
}
impl Default for Source {
    fn default() -> Self {
        Self { now: Arc::new(|| chrono::Local::now().naive_local()), uid: Arc::new(|| (0..16).map(|_| format!("{:02x}", random_below(256))).collect()) }
    }
}

/// 共有へ送り終えていないもの
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Unsent {
    pub items: i64,
    /// 諦めていない操作
    pub retryable: i64,
    /// 人が書いたコメント
    pub comments: i64,
    pub events: i64,
    pub recent_events: i64,
    /// 開いた・押しただけで積む印
    pub marks: i64,
}
impl Unsent {
    pub fn to_shared(&self) -> bool {
        self.retryable + self.comments + self.marks > 0
    }
    /// 止めてはいけない理由。空なら止めてよい。**待てば減るものだけ**を数える
    pub fn busy_reason(&self) -> String {
        let parts: Vec<String> = [("未反映の操作が", self.retryable), ("送っていないコメントが", self.comments), ("看板履歴へ送っていない記録が", self.recent_events)]
            .into_iter().filter(|(_, n)| *n > 0).map(|(what, n)| format!("{what} {n} 件")).collect();
        if parts.is_empty() { String::new() } else { format!("共有DBへ{}あります", parts.join("・")) }
    }
    pub fn to_history(&self) -> bool {
        self.events > 0
    }
    pub fn json(&self) -> J {
        json!({"items": self.items, "retryable_items": self.retryable, "comments": self.comments, "events": self.events, "recent_events": self.recent_events, "marks": self.marks})
    }
}

/// 共有DB から来た、1つのラインの看板
pub struct Incoming<'a> {
    pub line: &'a str,
    pub table: &'a str,
    pub key_column: &'a str,
    pub key_category: &'a str,
    pub column_map: J,
    pub categories: J,
    pub rows: Vec<KanbanItem>,
    pub path: &'a str,
}
/// そのラインの表が、共有DB のどこにあるか
pub struct LineSource {
    pub table: String,
    pub key_column: String,
    pub key_category: String,
    pub column_map: J,
    pub categories: J,
}

pub struct Store {
    pub path: String,
    pub host: String,
    pub source: Source,
    max_retry: u32,
    conn: Mutex<Connection>,
}

/// 手元DB の看板1枚(送っていない操作の印つき)
struct Kept {
    item: KanbanItem,
    dirty: bool,
    columns: String,
    base: String,
    synced: i64,
}

fn txt(row: &Row, name: &str) -> String {
    row.get(name).text_or_empty()
}
fn num(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Value::Int(i) => *i,
        other => py_int(&other.py_str()).unwrap_or(0),
    }
}
pub(super) fn as_json(row: &Row) -> J {
    J::Object(row.0.iter().map(|(k, v)| (k.clone(), match v {
        Value::Int(i) => (*i).into(),
        Value::Float(f) => (*f).into(),
        Value::Null => J::Null,
        other => other.py_str().into(),
    })).collect())
}
fn to_item(row: &Row) -> KanbanItem {
    KanbanItem {
        line: txt(row, "line"), mgmt_no: txt(row, "mgmt_no"), material: txt(row, "material"), size: txt(row, "size"), want: txt(row, "want"), unwant: txt(row, "unwant"),
        ordered_at: txt(row, "ordered_at"), shipped: txt(row, "shipped"), confirmed_at: txt(row, "confirmed_at"), permanent: txt(row, "permanent"), hold: txt(row, "hold"),
        hold_at: txt(row, "hold_at"), row_order: num(row, "row_order"), rev: num(row, "rev"), updated_at: txt(row, "updated_at"), updated_by: txt(row, "updated_by"),
    }
}
fn to_kept(row: &Row) -> Kept {
    Kept { item: to_item(row), dirty: num(row, "dirty") != 0, columns: txt(row, "dirty_columns"), base: txt(row, "dirty_base"), synced: num(row, "synced_gen") }
}

fn rows(conn: &Connection, sql: &str, params: &[&str]) -> Done<Vec<Row>> {
    rows_with(conn, sql, &params.iter().map(|p| (*p).into()).collect::<Vec<Value>>())
}
fn rows_with(conn: &Connection, sql: &str, params: &[Value]) -> Done<Vec<Row>> {
    Ok(select(conn, sql, params, &|b| Some(String::from_utf8_lossy(b).into_owned()))?)
}
fn number(conn: &Connection, sql: &str, params: &[Value]) -> Done<i64> {
    Ok(rows_with(conn, sql, params)?.first().and_then(|r| r.0.first()).map_or(0, |(_, v)| if let Value::Int(i) = v { *i } else { 0 }))
}
fn exec(conn: &Connection, sql: &str, params: &[Value]) -> Done<i64> {
    Ok(run(conn, sql, params)?)
}
fn texts(values: &[&str]) -> Vec<Value> {
    values.iter().map(|v| (*v).into()).collect()
}
fn put_meta(conn: &Connection, key: &str, value: &str) -> Done<()> {
    exec(conn, PUT_META, &texts(&[key, value])).map(|_| ())
}
fn next_counter(conn: &Connection, key: &str, floor: i64) -> Done<i64> {
    let current = rows(conn, "SELECT value FROM meta WHERE key = ?", &[key])?.first().and_then(|r| py_int(&txt(r, "value"))).unwrap_or(0);
    let value = current.max(floor) + 1;
    put_meta(conn, key, &value.to_string())?;
    Ok(value)
}
/// 看板の版。全部の行で1つの通し番号
fn next_rev(conn: &Connection) -> Done<i64> {
    let top = number(conn, "SELECT COALESCE(MAX(rev), 0) FROM kanban_item", &[])?;
    next_counter(conn, REV_SEQ, top)
}

pub fn load_base(raw: &str) -> Map<String, J> {
    match serde_json::from_str(raw) {
        Ok(J::Object(base)) => base,
        _ => Map::new(),
    }
}
fn split(columns: &str) -> Vec<&str> {
    columns.split(',').filter(|c| !c.is_empty()).collect()
}
fn merge_columns(existing: &str, changes: &Changes) -> String {
    let mut all = split(existing);
    all.extend(changes.iter().map(|(k, _)| *k));
    all.sort_unstable();
    all.dedup();
    all.join(",")
}
/// 押したときに見えていた元の値を足す(書き戻しは、この値の行にだけ書く)
fn merge_base(conn: &Connection, kept: &Kept, changes: &Changes) -> Done<String> {
    if !kept.columns.is_empty() && kept.base.is_empty() {
        return Ok(String::new());
    }
    let mut base = match serde_json::from_str(&kept.base) {
        Ok(J::Object(base)) => base,
        _ if kept.base.is_empty() => Map::new(),
        _ => return Ok(String::new()),
    };
    if base.is_empty() {
        base.insert("_ev".into(), number(conn, "SELECT COALESCE(MAX(id), 0) FROM kanban_event", &[])?.into());
    }
    for (col, _) in changes {
        if !base.contains_key(*col) {
            base.insert((*col).into(), kept.item.get(col).into());
        }
    }
    Ok(dumps(&J::Object(base)))
}
/// 送る前に消えた操作の、まだ送っていない出来事も下ろす
fn drop_events(conn: &Connection, line: &str, no: &str, base: &str) -> Done<()> {
    if let Some(from) = load_base(base).get("_ev").and_then(J::as_i64) {
        exec(conn, "DELETE FROM kanban_event WHERE sent = 0 AND line = ? AND mgmt_no = ? AND id > ? AND kind != ?",
             &[line.into(), no.into(), from.into(), events::SEEN.into()])?;
    }
    Ok(())
}
fn mark_read(conn: &Connection, line: &str, no: &str, id: i64) -> Done<()> {
    exec(conn, "INSERT INTO comment_read(line, mgmt_no, read_id) VALUES(?,?,?) ON CONFLICT(line, mgmt_no) DO UPDATE SET read_id = MAX(read_id, excluded.read_id)",
         &[line.into(), no.into(), id.into()]).map(|_| ())
}
/// 消えた・弾かれた操作を、画面に何と言うか
fn dropped_what(kept: &Kept) -> String {
    let cols = split(&kept.columns);
    let (has, on) = (|c: &str| cols.contains(&c), |c: &str| strip(kept.item.get(c)) == MARK_ON);
    let ordered = ["want", "unwant", "ordered_at"].iter().any(|c| has(c));
    let mut out = Vec::new();
    if ordered {
        out.push(if on("want") { "発注" } else { "発注の取り消し・届いた確認" });
    }
    if has("shipped") && (on("shipped") || !ordered) {
        out.push(if on("shipped") { "発送" } else { "発送の取り消し" });
    }
    if has("hold") && (on("hold") || !ordered) {
        out.push(if on("hold") { "注文中" } else { "注文中の取り消し" });
    }
    if out.is_empty() {
        out.push(if has("confirmed_at") { "確認" } else { "操作" });
    }
    out.join("・")
}

pub fn source_key(path: &str) -> String {
    casefold(strip(path).replace('/', "\\").trim_end_matches('\\'))
}

/// 知らせ1件
struct Notice {
    no: String,
    material: String,
    size: String,
    what: String,
}
impl From<&Kept> for Notice {
    fn from(k: &Kept) -> Self {
        Self { no: k.item.mgmt_no.clone(), material: k.item.material.clone(), size: k.item.size.clone(), what: dropped_what(k) }
    }
}

impl Store {
    pub fn open(path: &str, host: &str, busy: Duration, max_retry: u32, source: Source) -> Done<Self> {
        if let Some(parent) = Path::new(path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(busy)?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL")?;
        let shared = path.replace('/', "\\").starts_with("\\\\");
        let set = |mode: &str| conn.query_row(&format!("PRAGMA journal_mode = {mode}"), [], |r| r.get::<_, String>(0));
        // 共有フォルダの上では WAL を使えない
        if shared || !set("wal")?.eq_ignore_ascii_case("wal") {
            set("TRUNCATE")?;
        }
        let me = Self { path: path.into(), host: host.into(), source, max_retry, conn: Mutex::new(conn) };
        me.ensure_schema()?;
        Ok(me)
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn now(&self) -> NaiveDateTime {
        (self.source.now)()
    }
    fn stamp(&self) -> String {
        self.now().format(STAMP).to_string()
    }
    fn ago(&self, back: Days) -> String {
        (self.now() - back).format(STAMP).to_string()
    }

    /// 他が使っているときだけ、待ってやり直す
    fn retry<T>(&self, caller: &str, mut work: impl FnMut() -> Done<T>) -> Done<T> {
        let mut attempt = 0;
        loop {
            match work() {
                Err(Fail::Sql(e)) if is_lock_error(&error_text(&e)) => {
                    let why = error_text(&e);
                    if attempt >= self.max_retry {
                        log::error(NAME, &format!("{caller}: ロック競合で最終失敗 ({why})"));
                        return Err(Fail::Locked(why));
                    }
                    attempt += 1;
                    log::warn(NAME, &format!("{caller}: ロック競合 リトライ {attempt} 回目 ({why})"));
                    std::thread::sleep(Duration::from_secs(attempt.into()));
                }
                done => return done,
            }
        }
    }
    /// まとめて確定する。途中で失敗したら、無かったことにする
    fn write<T>(&self, caller: &str, work: impl Fn(&Connection) -> Done<T>) -> Done<T> {
        self.retry(caller, || {
            let conn = self.conn();
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let done = work(&conn).and_then(|v| conn.execute_batch("COMMIT").map(|()| v).map_err(Fail::Sql));
            if done.is_err() && !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            done
        })
    }

    fn ensure_schema(&self) -> Done<()> {
        self.retry("ensure_schema", || {
            let conn = self.conn();
            conn.execute_batch(SCHEMA)?;
            for (table, column, kind) in ADDED {
                if !rows(&conn, &format!("PRAGMA table_info({table})"), &[])?.iter().any(|r| txt(r, "name") == column) {
                    log::info(NAME, &format!("ensure_schema: {table} に列 {column} を追加します"));
                    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
                }
            }
            Ok(())
        })?;
        self.set_meta("schema_version", SCHEMA_VERSION)?;
        // 手入れに失敗しても、起動は止めない
        let quiet = |what: &str, done: Done<()>| if let Err(e) = done {
            log::error(NAME, &format!("{what}でエラー: {e}"));
        };
        quiet("行の版の振り直し", self.renumber_shared_revs());
        quiet("操作履歴の片付け", (|| {
            let cut = self.ago(Days::days(30));
            let removed = self.write("prune_operation_log", |c| exec(c, "DELETE FROM operation_log WHERE at < ?", &texts(&[&cut])))?;
            if removed > 0 {
                log::info(NAME, &format!("古い操作履歴を {removed} 件 片付けました"));
            }
            let cut = self.ago(Days::days(90));
            self.write("prune_sent_events", |c| exec(c, "DELETE FROM kanban_event WHERE sent = 1 AND at < ?", &texts(&[&cut]))).map(|_| ())
        })());
        quiet("送り直しの準備", (|| {
            let n = self.write("requeue_failures", |c| exec(c, "UPDATE kanban_item SET sync_attempts = 0, sync_error = '' WHERE dirty = 1 AND sync_error LIKE ?",
                                                           &[format!("%{URI_AUTHORITY_FAILURE}%").into()]))?;
            if n > 0 {
                log::info(NAME, &format!("共有フォルダへ書けなかった不具合で止まっていた操作を {n} 件 送り直します"));
            }
            Ok(())
        })());
        Ok(())
    }

    fn renumber_shared_revs(&self) -> Done<()> {
        if rows(&self.conn(), "SELECT 1 FROM kanban_item GROUP BY rev HAVING COUNT(*) > 1 LIMIT 1", &[])?.is_empty() {
            return Ok(());
        }
        self.write("renumber_revs", |c| {
            for r in rows(c, "SELECT line, mgmt_no FROM kanban_item ORDER BY line, row_order, mgmt_no", &[])? {
                exec(c, "UPDATE kanban_item SET rev = ? WHERE line = ? AND mgmt_no = ?", &[next_rev(c)?.into(), txt(&r, "line").into(), txt(&r, "mgmt_no").into()])?;
            }
            Ok(())
        })?;
        log::info(NAME, "行の版を通し番号に振り直しました");
        Ok(())
    }

    // ---------------------------------------------------------------- 覚え書き
    pub fn get_meta(&self, key: &str) -> Done<String> {
        Ok(rows(&self.conn(), "SELECT value FROM meta WHERE key = ?", &[key])?.first().map_or_else(String::new, |r| txt(r, "value")))
    }
    pub fn set_meta(&self, key: &str, value: &str) -> Done<()> {
        self.write("set_meta", |c| put_meta(c, key, value))
    }
    fn counter(&self, key: &str) -> Done<i64> {
        Ok(py_int(&self.get_meta(key)?).unwrap_or(0))
    }
    /// 状態の番号。画面は、いまより古い番号の盤を描かない
    pub fn state_stamp(&self) -> Done<i64> {
        self.counter(REV_SEQ)
    }
    pub fn sync_generation(&self) -> Done<i64> {
        self.counter(SYNC_GEN)
    }

    // ---------------------------------------------------------------- 取り込み
    /// 1つのラインを入れ直す。返すのは(足した・直した・守った)件数。
    /// 送っていない操作の欄と、`synced_before` のあとに送った行は、古い写しで戻さない
    pub fn import_line(&self, given: &Incoming, synced_before: i64, records_seen: bool) -> Done<(usize, usize, usize)> {
        let (line, now) = (given.line, self.stamp());
        let (counts, dropped, replaced) = self.write("import_line", |c| {
            exec(c, "INSERT INTO line_source(line, table_name, key_column, key_category, column_map, categories, source_path, imported_at) VALUES(?,?,?,?,?,?,?,?) \
                     ON CONFLICT(line) DO UPDATE SET table_name = excluded.table_name, key_column = excluded.key_column, key_category = excluded.key_category, \
                     column_map = excluded.column_map, categories = excluded.categories, source_path = excluded.source_path, imported_at = excluded.imported_at",
                 &texts(&[line, given.table, given.key_column, given.key_category, &dumps(&given.column_map), &dumps(&given.categories), given.path, &now]))?;
            let existing: Vec<Kept> = rows(c, "SELECT mgmt_no, dirty, dirty_columns, dirty_base, material, size, want, unwant, ordered_at, shipped, confirmed_at, permanent, \
                                               hold, hold_at, row_order, synced_gen FROM kanban_item WHERE line = ?", &[line])?.iter().map(to_kept).collect();
            let by_no: HashMap<&str, &Kept> = existing.iter().map(|k| (k.item.mgmt_no.as_str(), k)).collect();
            let arrived: Vec<String> = given.rows.iter().map(|r| r.mgmt_no.clone()).filter(|n| !n.is_empty()).collect();
            let (pairs, unclear) = keys::pair(&arrived, &existing.iter().map(|k| k.item.mgmt_no.clone()).collect::<Vec<_>>());
            if !unclear.is_empty() {
                let mut names: Vec<&str> = unclear.iter().map(String::as_str).collect();
                names.sort_unstable();
                log::warn(NAME, &format!("管理番号の書き方が違う看板が複数あり、手元の看板と結べませんでした(未送信の操作は残します): {line} / {}", names.join("、")));
            }
            let pairs: HashMap<&str, &str> = pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let (mut seen, mut newly, mut replaced, mut counts) = (HashSet::new(), Vec::new(), Vec::new(), (0, 0, 0));
            for (order, row) in given.rows.iter().enumerate().filter(|(_, r)| !r.mgmt_no.is_empty()) {
                let no = *pairs.get(row.mgmt_no.as_str()).unwrap_or(&row.mgmt_no.as_str());
                if !seen.insert(no) {
                    log::warn(NAME, &format!("同じ管理番号の看板が共有DBに2行あります(後の行は見送ります): {line} / {}", row.mgmt_no));
                    continue;
                }
                let current = by_no.get(no).copied();
                if records_seen && !existing.is_empty() && row.is_ordered() && current.is_none_or(|k| !k.item.is_ordered() || k.item.ordered_at != row.ordered_at) {
                    newly.push((no, row));
                }
                let order = order as i64;
                match current {
                    None => {
                        let mut values = texts(&[line, no]);
                        values.extend(INCOMING.iter().map(|f| row.get(f).into()));
                        values.extend([order.into(), next_rev(c)?.into(), now.as_str().into(), "import".into()]);
                        exec(c, "INSERT INTO kanban_item(line, mgmt_no, material, size, want, unwant, ordered_at, shipped, confirmed_at, permanent, hold, hold_at, \
                                 row_order, rev, updated_at, updated_by, dirty) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,0)", &values)?;
                        counts.0 += 1;
                    }
                    // 送る前に看板が入れ替わった。前の看板への操作は、新しい看板に乗せない
                    Some(k) if k.dirty && strip(&k.item.material) != strip(&row.material) => {
                        replaced.push(k);
                        counts.1 += usize::from(refresh(c, line, no, order, row, k, &now)?);
                    }
                    Some(k) if k.dirty => {
                        protect(c, line, no, order, row, k, &split(&k.columns), &now)?;
                        counts.2 += 1;
                    }
                    Some(k) if k.synced > synced_before => {
                        protect(c, line, no, order, row, k, &STATES, &now)?;
                        counts.2 += 1;
                    }
                    Some(k) => counts.1 += usize::from(refresh(c, line, no, order, row, k, &now)?),
                }
            }
            for (no, row) in newly {
                exec(c, ADD_EVENT, &texts(&[&(self.source.uid)(), &now, line, no, events::SEEN, &row.material, &row.size, &row.ordered_at, &self.host]))?;
            }
            // 共有DB から消えた行は、手元からも消す(どの看板か決められない、送っていない行は残す)
            let gone: Vec<&Kept> = existing.iter().filter(|k| !seen.contains(k.item.mgmt_no.as_str()) && !(k.dirty && unclear.contains(&keys::normalize_str(&k.item.mgmt_no)))).collect();
            let dropped: Vec<&Kept> = gone.iter().copied().filter(|k| k.dirty).collect();
            for k in dropped.iter().chain(&replaced) {
                drop_events(c, line, &k.item.mgmt_no, &k.base)?;
            }
            for k in &gone {
                exec(c, "DELETE FROM kanban_item WHERE line = ? AND mgmt_no = ?", &texts(&[line, &k.item.mgmt_no]))?;
            }
            let notices = |list: &[&Kept]| list.iter().map(|k| Notice::from(*k)).collect::<Vec<_>>();
            Ok((counts, notices(&dropped), notices(&replaced)))
        })?;
        if !dropped.is_empty() {
            let names: Vec<&str> = dropped.iter().map(|n| n.no.as_str()).collect();
            log::warn(NAME, &format!("共有DBから消された看板の未反映の操作を捨てました(送り先がありません): {line} / 管理番号 {}", names.join("、")));
        }
        if !replaced.is_empty() {
            let names: Vec<String> = replaced.iter().map(|n| format!("{}({} {})", n.no, n.material, n.size)).collect();
            log::warn(NAME, &format!("送る前に看板が入れ替わっていたので、前の看板への操作を下ろしました(新しい看板には乗せません): {line} / {}", names.join("、")));
        }
        if !dropped.is_empty() || !replaced.is_empty() {
            self.remember_dropped(line, dropped.into_iter().chain(replaced), "removed")?;
        }
        Ok(counts)
    }

    fn remember_dropped(&self, line: &str, notices: impl Iterator<Item = Notice>, reason: &str) -> Done<()> {
        let mut notes: Vec<J> = serde_json::from_str(&self.get_meta(DROPPED)?).unwrap_or_default();
        let at = self.now().format("%Y-%m-%d %H:%M:%S").to_string();
        notes.extend(notices.map(|n| json!({"at": at, "line": line, "label": display_name(line), "mgmt_no": n.no, "material": n.material, "size": n.size, "what": n.what, "reason": reason})));
        notes.drain(..notes.len().saturating_sub(DROPPED_KEEP));
        self.set_meta(DROPPED, &dumps(&notes.into()))
    }
    pub fn dropped_notices(&self) -> Done<Vec<J>> {
        let notes: Vec<J> = serde_json::from_str(&self.get_meta(DROPPED)?).unwrap_or_default();
        Ok(notes.into_iter().filter(J::is_object).collect())
    }
    pub fn clear_dropped_notices(&self) -> Done<()> {
        self.set_meta(DROPPED, "[]")
    }

    pub fn line_source(&self, line: &str) -> Done<Option<LineSource>> {
        let found = rows(&self.conn(), "SELECT * FROM line_source WHERE line = ?", &[line])?;
        let read = |r: &Row, name: &str| serde_json::from_str(&txt(r, name)).unwrap_or(J::Null);
        Ok(found.first().map(|r| LineSource {
            table: txt(r, "table_name"), key_column: txt(r, "key_column"), key_category: txt(r, "key_category"), column_map: read(r, "column_map"), categories: read(r, "categories"),
        }))
    }
    pub fn imported_lines(&self) -> Done<Vec<String>> {
        Ok(rows(&self.conn(), "SELECT line FROM line_source ORDER BY line", &[])?.iter().map(|r| txt(r, "line")).collect())
    }

    // ---------------------------------------------------------------- 看板
    pub fn items(&self, line: &str) -> Done<Vec<KanbanItem>> {
        Ok(rows(&self.conn(), &format!("SELECT {ITEM} FROM kanban_item WHERE line = ? ORDER BY row_order, mgmt_no"), &[line])?.iter().map(to_item).collect())
    }
    pub fn item(&self, line: &str, no: &str) -> Done<Option<KanbanItem>> {
        Ok(rows(&self.conn(), &format!("SELECT {ITEM} FROM kanban_item WHERE line = ? AND mgmt_no = ?"), &[line, no])?.first().map(to_item))
    }
    /// 盤が変わったかを見る印
    pub fn change_token(&self) -> Done<String> {
        let conn = self.conn();
        let head = &rows(&conn, "SELECT COUNT(*) AS c, COALESCE(SUM(rev), 0) AS s, COALESCE(MAX(updated_at), '') AS m FROM kanban_item", &[])?[0];
        let extra = &rows(&conn, "SELECT (SELECT COUNT(*) FROM kanban_comment) || '/' || (SELECT COALESCE(MAX(id), 0) FROM kanban_comment) || '/' || \
                                  (SELECT COALESCE(SUM(read_id), 0) FROM comment_read) AS e", &[])?[0];
        Ok(format!("{}:{}:{}:{}", num(head, "c"), num(head, "s"), txt(head, "m"), txt(extra, "e")))
    }

    fn press(&self, c: &Connection, kept: &Kept, changes: &Changes, now: &str) -> Done<bool> {
        let item = &kept.item;
        let columns = merge_columns(&kept.columns, changes);
        let base = merge_base(c, kept, changes)?;
        let sets: String = changes.iter().map(|(k, _)| format!("{k} = ?, ")).collect();
        let mut values: Vec<Value> = changes.iter().map(|(_, v)| v.as_str().into()).collect();
        values.extend([next_rev(c)?.into(), now.into(), self.host.as_str().into(), columns.into(), base.into(), item.line.as_str().into(), item.mgmt_no.as_str().into(), item.rev.into()]);
        Ok(exec(c, &format!("UPDATE kanban_item SET {sets}rev = ?, updated_at = ?, updated_by = ?, dirty = 1, dirty_columns = ?, dirty_base = ?, \
                             sync_attempts = 0, sync_error = '' WHERE line = ? AND mgmt_no = ? AND rev = ?"), &values)? > 0)
    }

    /// 1枚の操作。`expected` は画面が見ていた版
    pub fn apply_transition(&self, line: &str, no: &str, operation: &str, expected: i64,
                            compute: impl Fn(&KanbanItem) -> Result<Changes, Refused>) -> Done<()> {
        self.write(&format!("apply_transition({operation})"), |c| {
            let found = rows(c, &format!("SELECT {ITEM}, dirty_columns, dirty_base FROM kanban_item WHERE line = ? AND mgmt_no = ?"), &[line, no])?;
            let Some(kept) = found.first().map(to_kept) else {
                return Err(Fail::Conflict(format!("対象の項目が見つかりません(ライン={line}, 管理番号={no})。画面を更新してからやり直してください。")));
            };
            if kept.item.rev != expected {
                return Err(Fail::Conflict("他の端末が同じ項目を更新しました。画面を更新してからやり直してください。".into()));
            }
            let changes = compute(&kept.item).map_err(Fail::Refused)?;
            if changes.is_empty() {
                return Ok(());
            }
            let now = self.stamp();
            if !self.press(c, &kept, &changes, &now)? {
                return Err(Fail::Conflict("更新対象が見つかりませんでした。他の端末で変更された可能性があります。".into()));
            }
            self.log(c, line, no, operation, &dumps(&changes.iter().map(|(k, v)| ((*k).to_string(), J::from(v.as_str()))).collect::<Map<_, _>>().into()))?;
            self.record_events(c, &kept.item, &changes, &now)
        })
    }

    /// まとめての操作。画面が見ていた版のままの行だけを動かす。動かした番号を返す
    pub fn apply_batch(&self, line: &str, operation: &str, expected: &HashMap<String, i64>,
                       select: impl Fn(&KanbanItem) -> bool, changes_for: impl Fn(&KanbanItem) -> Changes) -> Done<Vec<String>> {
        self.write(&format!("apply_batch({operation})"), |c| {
            let found = rows(c, &format!("SELECT {ITEM}, dirty_columns, dirty_base FROM kanban_item WHERE line = ? ORDER BY row_order, mgmt_no"), &[line])?;
            let targets: Vec<Kept> = found.iter().map(to_kept).filter(|k| select(&k.item) && expected.get(&k.item.mgmt_no) == Some(&k.item.rev)).collect();
            if targets.is_empty() {
                return Ok(Vec::new());
            }
            let (now, mut done) = (self.stamp(), Vec::new());
            for kept in &targets {
                let changes = changes_for(&kept.item);
                if !changes.is_empty() && self.press(c, kept, &changes, &now)? {
                    self.record_events(c, &kept.item, &changes, &now)?;
                    done.push(kept.item.mgmt_no.clone());
                }
            }
            self.log(c, line, "", operation, &format!("対象 {} 件", done.len()))?;
            Ok(done)
        })
    }

    // ---------------------------------------------------------------- 開いている端末
    pub fn line_statuses(&self) -> Done<Vec<Row>> {
        rows(&self.conn(), "SELECT line, sort_order, remote_status, remote_stamp, remote_host, seen_at FROM line_status ORDER BY sort_order, line", &[])
    }
    pub fn max_status_sort_order(&self) -> Done<i64> {
        number(&self.conn(), "SELECT MAX(sort_order) AS m FROM line_status", &[])
    }
    /// (ライン・並び・状態・相手の時刻・端末)。相手の時刻が変わったときだけ、見た時刻を進める
    pub fn upsert_line_status(&self, list: &[(String, i64, String, String, String)]) -> Done<()> {
        let now = self.stamp();
        self.write("upsert_line_status_rows", |c| {
            for (line, order, status, stamp, host) in list {
                let old = rows(c, "SELECT remote_stamp, seen_at FROM line_status WHERE line = ?", &[line])?;
                let seen = old.first().filter(|r| !txt(r, "seen_at").is_empty() && txt(r, "remote_stamp") == *stamp).map_or_else(|| now.clone(), |r| txt(r, "seen_at"));
                exec(c, "INSERT INTO line_status(line, sort_order, remote_status, remote_stamp, remote_host, seen_at) VALUES(?,?,?,?,?,?) \
                         ON CONFLICT(line) DO UPDATE SET sort_order = excluded.sort_order, remote_status = excluded.remote_status, \
                         remote_stamp = excluded.remote_stamp, remote_host = excluded.remote_host, seen_at = excluded.seen_at",
                     &[line.as_str().into(), (*order).into(), status.as_str().into(), stamp.as_str().into(), host.as_str().into(), seen.into()])?;
            }
            Ok(())
        })
    }

    // ---------------------------------------------------------------- 送っていない操作
    pub fn pending_items(&self) -> Done<Vec<Row>> {
        rows_with(&self.conn(), "SELECT line, mgmt_no, rev, material, size, want, unwant, ordered_at, shipped, confirmed_at, hold, hold_at, sync_attempts, dirty_columns, dirty_base \
                                 FROM kanban_item WHERE dirty = 1 AND sync_attempts < ? ORDER BY line, row_order LIMIT 500", &[MAX_SYNC_ATTEMPTS.into()])
    }
    /// 送れた行の印を下ろす。送っているあいだに押し直された行は、元の値だけを送った値に進める。下ろした数を返す
    pub fn mark_synced(&self, sent: &[Sent]) -> Done<usize> {
        if sent.is_empty() {
            return Ok(0);
        }
        self.write("mark_items_synced", |c| {
            let (gen, mut cleared) = (next_counter(c, SYNC_GEN, 0)?, 0);
            for s in sent {
                let n = exec(c, &format!("UPDATE kanban_item SET {CLEAN}, synced_gen = ? WHERE line = ? AND mgmt_no = ? AND rev = ?"),
                             &[gen.into(), s.line.as_str().into(), s.no.as_str().into(), s.rev.into()])?;
                cleared += n as usize;
                if n > 0 || s.values.is_empty() {
                    continue;
                }
                let found = rows(c, "SELECT dirty_base FROM kanban_item WHERE line = ? AND mgmt_no = ? AND dirty = 1", &[&s.line, &s.no])?;
                let mut base = found.first().map(|r| load_base(&txt(r, "dirty_base"))).unwrap_or_default();
                if base.is_empty() {
                    continue;
                }
                for (name, value) in &s.values {
                    if let Some(old) = base.get_mut(*name) {
                        *old = value.as_str().into();
                    }
                }
                exec(c, "UPDATE kanban_item SET dirty_base = ? WHERE line = ? AND mgmt_no = ?", &texts(&[&dumps(&base.into()), &s.line, &s.no]))?;
            }
            Ok(cleared)
        })
    }
    /// 送れなかった理由を残す。`count` が偽なら、諦めの回数に数えない
    pub fn mark_failed(&self, line: &str, nos: &[&str], message: &str, count: bool) -> Done<()> {
        if nos.is_empty() {
            return Ok(());
        }
        self.write("mark_items_failed", |c| {
            for no in nos {
                exec(c, "UPDATE kanban_item SET sync_attempts = sync_attempts + ?, sync_error = ? WHERE line = ? AND mgmt_no = ?",
                     &[i64::from(count).into(), head(message, 500).into(), line.into(), (*no).into()])?;
            }
            Ok(())
        })
    }
    /// ほかの端末が先に変えていた操作を下ろし、共有DB の値に合わせる
    pub fn drop_conflicted(&self, line: &str, no: &str, rev: i64, shared: &[(&'static str, String)], notify: bool) -> Done<bool> {
        let before = self.write("drop_conflicted", |c| {
            let found = rows_with(c, "SELECT * FROM kanban_item WHERE line = ? AND mgmt_no = ? AND rev = ? AND dirty = 1", &[line.into(), no.into(), rev.into()])?;
            let Some(kept) = found.first().map(to_kept) else {
                return Ok(None);
            };
            let sets: String = shared.iter().map(|(k, _)| format!("{k} = ?, ")).collect();
            let mut values: Vec<Value> = shared.iter().map(|(_, v)| v.as_str().into()).collect();
            values.extend([next_rev(c)?.into(), self.stamp().into(), line.into(), no.into()]);
            exec(c, &format!("UPDATE kanban_item SET {sets}rev = ?, updated_at = ?, updated_by = 'import', {CLEAN} WHERE line = ? AND mgmt_no = ?"), &values)?;
            drop_events(c, line, no, &kept.base)?;
            let mine: Map<String, J> = shared.iter().map(|(k, _)| ((*k).into(), kept.item.get(k).into())).collect();
            let theirs: Map<String, J> = shared.iter().map(|(k, v)| ((*k).into(), v.as_str().into())).collect();
            self.log(c, line, no, "drop_conflicted", &dumps(&json!({"手元": mine, "共有DB": theirs})))?;
            Ok(Some(Notice::from(&kept)))
        })?;
        let Some(notice) = before else {
            return Ok(false);
        };
        if notify {
            self.remember_dropped(line, std::iter::once(notice), "conflict")?;
        }
        Ok(true)
    }
    /// その理由で諦めていた操作を、また送る
    pub fn revive_failed(&self, contains: &str) -> Done<i64> {
        self.write("revive_failed", |c| exec(c, "UPDATE kanban_item SET sync_attempts = 0 WHERE dirty = 1 AND sync_attempts > 0 AND instr(sync_error, ?) > 0", &texts(&[contains])))
    }
    pub fn retry_failed(&self) -> Done<i64> {
        self.write("retry_failed", |c| exec(c, "UPDATE kanban_item SET sync_attempts = 0 WHERE dirty = 1 AND sync_attempts > 0", &[]))
    }
    pub fn dirty_sync_error(&self) -> Done<String> {
        Ok(rows(&self.conn(), "SELECT sync_error FROM kanban_item WHERE dirty = 1 AND sync_error != '' ORDER BY updated_at DESC LIMIT 1", &[])?.first().map_or_else(String::new, |r| txt(r, "sync_error")))
    }
    fn listed(&self, sql: &str, params: &[Value]) -> Done<Vec<J>> {
        Ok(rows_with(&self.conn(), sql, params)?.iter().map(as_json).collect())
    }
    pub fn pending_details(&self) -> Done<Vec<J>> {
        self.listed("SELECT line, mgmt_no, material, size, dirty_columns, sync_attempts, sync_error, updated_at FROM kanban_item WHERE dirty = 1 \
                     ORDER BY updated_at, line, row_order LIMIT 50", &[])
    }
    pub fn sync_failures(&self) -> Done<Vec<J>> {
        self.listed("SELECT line, mgmt_no, sync_attempts, sync_error FROM kanban_item WHERE dirty = 1 AND sync_attempts >= ?", &[MAX_SYNC_ATTEMPTS.into()])
    }
    /// 送れない操作を捨てる(設定画面)
    pub fn discard_failed(&self) -> Done<Vec<J>> {
        let list = self.listed("SELECT line, mgmt_no, material, size, dirty_columns, want, shipped, hold, sync_attempts, sync_error, updated_at FROM kanban_item \
                                WHERE dirty = 1 AND sync_attempts > 0 ORDER BY line, row_order", &[])?;
        if list.is_empty() {
            return Ok(list);
        }
        let of = |r: &J, k: &str| r[k].as_str().unwrap_or("").to_string();
        self.write("discard_failed", |c| {
            for r in &list {
                exec(c, &format!("UPDATE kanban_item SET {CLEAN} WHERE line = ? AND mgmt_no = ?"), &texts(&[&of(r, "line"), &of(r, "mgmt_no")]))?;
            }
            for r in &list {
                self.log(c, &of(r, "line"), &of(r, "mgmt_no"), "discard_unsent", &dumps(r))?;
            }
            Ok(())
        })?;
        for r in &list {
            log::warn(NAME, &format!("送れない操作を捨てました: {}/{} 列={} 理由={}", of(r, "line"), of(r, "mgmt_no"), of(r, "dirty_columns"), of(r, "sync_error")));
        }
        Ok(list)
    }
    pub fn has_unsent(&self, line: &str, no: &str) -> Done<bool> {
        let found = rows(&self.conn(), "SELECT mgmt_no FROM kanban_item WHERE line = ? AND dirty = 1", &[line])?;
        Ok(found.iter().any(|r| keys::same(r.get("mgmt_no"), &no.into())))
    }
    pub fn unsent(&self) -> Done<Unsent> {
        let (since, conn) = (self.ago(Days::hours(EVENT_WAIT_HOURS)), self.conn());
        let one = |sql: &str, p: Value| Ok::<_, Fail>(rows_with(&conn, sql, &[p])?.swap_remove(0));
        let i = one("SELECT COUNT(*) AS a, COALESCE(SUM(CASE WHEN sync_attempts < ? THEN 1 ELSE 0 END), 0) AS b FROM kanban_item WHERE dirty = 1", MAX_SYNC_ATTEMPTS.into())?;
        let e = one("SELECT COUNT(*) AS a, COALESCE(SUM(CASE WHEN at >= ? THEN 1 ELSE 0 END), 0) AS b FROM kanban_event WHERE sent = 0", since.into())?;
        let m = one("SELECT COUNT(*) AS a, COALESCE(SUM(CASE WHEN kind = ? THEN 1 ELSE 0 END), 0) AS b FROM kanban_comment WHERE sent = 0", COMMENT.into())?;
        Ok(Unsent { items: num(&i, "a"), retryable: num(&i, "b"), events: num(&e, "a"), recent_events: num(&e, "b"), comments: num(&m, "b"), marks: num(&m, "a") - num(&m, "b") })
    }
    pub fn pending_count(&self) -> Done<i64> {
        number(&self.conn(), "SELECT COUNT(*) AS c FROM kanban_item WHERE dirty = 1", &[])
    }

    /// 書き戻しは、同じ手元DB で1つだけ
    pub fn acquire_lock(&self, name: &str) -> Done<bool> {
        self.write("acquire_lock", |c| {
            let (now, stale) = (self.stamp(), self.ago(Days::seconds(120)));
            let found = rows(c, "SELECT owner, heartbeat_at FROM app_lock WHERE name = ?", &[name])?;
            match found.first() {
                None => exec(c, "INSERT INTO app_lock(name, owner, acquired_at, heartbeat_at) VALUES(?,?,?,?)", &texts(&[name, &self.host, &now, &now]))?,
                Some(r) if txt(r, "owner") == self.host || txt(r, "heartbeat_at") < stale => exec(
                    c, "UPDATE app_lock SET owner = ?, heartbeat_at = ?, acquired_at = CASE WHEN owner = ? THEN acquired_at ELSE ? END WHERE name = ?",
                    &texts(&[&self.host, &now, &self.host, &now, name]))?,
                Some(_) => return Ok(false),
            };
            Ok(true)
        })
    }
    pub fn release_lock(&self, name: &str) -> Done<()> {
        self.write("release_lock", |c| exec(c, "DELETE FROM app_lock WHERE name = ? AND owner = ?", &texts(&[name, &self.host])).map(|_| ()))
    }

    // ---------------------------------------------------------------- 出来事とコメント
    fn record_events(&self, c: &Connection, before: &KanbanItem, changes: &Changes, now: &str) -> Done<()> {
        let kinds = events::classify(before, changes);
        self.close_comments_on(c, before, &kinds, now)?;
        for kind in kinds {
            let ordered = changes.iter().find(|(k, v)| *k == "ordered_at" && !v.is_empty()).map_or(now, |(_, v)| v);
            let at = if kind == events::ORDERED { ordered } else { &before.ordered_at };
            exec(c, ADD_EVENT, &texts(&[&(self.source.uid)(), now, &before.line, &before.mgmt_no, kind, &before.material, &before.size, at, &self.host]))?;
        }
        Ok(())
    }
    /// ボタンで状態が変わったら、それまでのコメントは確認済みにする
    fn close_comments_on(&self, c: &Connection, before: &KanbanItem, kinds: &[&str], now: &str) -> Done<()> {
        let (reason, closing, who) = (comments::close_reason(kinds), comments::closes_round(kinds), [before.line.as_str(), before.mgmt_no.as_str()]);
        if reason.is_empty() {
            return Ok(());
        }
        let last = number(c, "SELECT COALESCE(MAX(id), 0) FROM kanban_comment WHERE line = ? AND mgmt_no = ? AND kind IN (?, ?)", &texts(&[who[0], who[1], CLOSE, CONFIRM]))?;
        let open = !rows(c, &format!("SELECT 1 FROM kanban_comment c WHERE c.line = ? AND c.mgmt_no = ? AND {OPEN_COMMENT} LIMIT 1"), &who)?.is_empty();
        let new = !rows_with(c, "SELECT 1 FROM kanban_comment WHERE line = ? AND mgmt_no = ? AND kind = ? AND id > ? LIMIT 1", &[who[0].into(), who[1].into(), COMMENT.into(), last.into()])?.is_empty();
        if !open || (!closing && !new) {
            return Ok(());
        }
        let actor = comments::actor_of(kinds);
        self.share_read(c, who[0], who[1], actor, now)?;
        exec(c, ADD_COMMENT, &texts(&[&(self.source.uid)(), now, who[0], who[1], if closing { CLOSE } else { CONFIRM }, actor, &self.host, &reason])).map(|_| ())
    }
    pub fn unsent_events(&self) -> Done<Vec<Row>> {
        rows(&self.conn(), "SELECT id, uid, at, line, mgmt_no, kind, material, size, ordered_at, host FROM kanban_event WHERE sent = 0 ORDER BY id LIMIT 500", &[])
    }
    pub fn unsent_comments(&self) -> Done<Vec<Row>> {
        rows(&self.conn(), "SELECT id, uid, at, line, mgmt_no, kind, side, host, body FROM kanban_comment WHERE sent = 0 ORDER BY id LIMIT 500", &[])
    }
    pub fn mark_sent(&self, table: &str, ids: &[i64]) -> Done<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.write("mark_sent", |c| {
            ids.iter().try_for_each(|id| exec(c, &format!("UPDATE {table} SET sent = 1 WHERE id = ?"), &[(*id).into()]).map(|_| ()))
        })
    }
    pub fn unsent_event_count(&self) -> Done<i64> {
        number(&self.conn(), "SELECT COUNT(*) FROM kanban_event WHERE sent = 0", &[])
    }
    /// 送っていないコメント。`marks` が偽なら、人が書いたものだけ
    pub fn unsent_comment_count(&self, marks: bool) -> Done<i64> {
        number(&self.conn(), "SELECT COUNT(*) FROM kanban_comment WHERE sent = 0 AND (? OR kind = ?)", &[i64::from(marks).into(), COMMENT.into()])
    }
    pub fn add_comment(&self, line: &str, no: &str, side: &str, body: &str) -> Done<()> {
        let (now, uid) = (self.stamp(), (self.source.uid)());
        self.write("add_comment", |c| {
            exec(c, ADD_COMMENT, &texts(&[&uid, &now, line, no, COMMENT, side, &self.host, body]))?;
            mark_read(c, line, no, c.last_insert_rowid())?;
            self.share_read(c, line, no, side, &now).map(|_| ())
        })
    }
    /// マスタで看板を消した
    pub fn close_comments(&self, line: &str, no: &str) -> Done<()> {
        let now = self.stamp();
        self.write("close_comments", |c| exec(c, ADD_COMMENT, &texts(&[&(self.source.uid)(), &now, line, no, CLOSE, "", &self.host, "マスタで看板を消した"])).map(|_| ()))
    }
    /// その看板のやり取り。`open` は、いまの回。`closed` は、前の回(新しいコメント `history` 件まで)
    pub fn comment_thread(&self, line: &str, no: &str, history: usize) -> Done<J> {
        let all = rows(&self.conn(), "SELECT id, uid, at, kind, side, host, body, sent FROM kanban_comment WHERE line = ? AND mgmt_no = ? ORDER BY id", &[line, no])?;
        let of = |kind: &str| all.iter().filter(move |r| txt(r, "kind") == kind).collect::<Vec<_>>();
        let (closes, marks) = (of(CLOSE), of(READ));
        let last_id = closes.iter().map(|r| num(r, "id")).max().unwrap_or(0);
        let last_at = closes.iter().map(|r| txt(r, "at")).max().unwrap_or_default();
        let (mut now, mut older) = (Vec::new(), Vec::new());
        for r in &all {
            let kind = txt(r, "kind");
            let mut body = txt(r, "body");
            if ![COMMENT, CLOSE, CONFIRM].contains(&kind.as_str()) {
                continue;
            }
            if kind != COMMENT && body.is_empty() {
                body = "片付けた".into();
            }
            let mut shown = json!({"at": txt(r, "at"), "kind": kind, "side": txt(r, "side"), "host": txt(r, "host"), "body": body, "unsent": num(r, "sent") == 0});
            if kind == COMMENT {
                let (uid, side) = (txt(r, "uid"), txt(r, "side"));
                let seen = marks.iter().filter(|m| txt(m, "side") != side && txt(m, "body").split_whitespace().any(|u| u == uid)).min_by_key(|m| txt(m, "at"));
                shown["read"] = seen.map_or(J::Null, |m| json!({"at": txt(m, "at"), "side": txt(m, "side"), "host": txt(m, "host")}));
            }
            if num(r, "id") > last_id || txt(r, "at") > last_at {
                if !now.is_empty() || kind == COMMENT { // いまの回はコメントから始める
                    now.push(shown);
                }
            } else {
                older.push(shown);
            }
        }
        let firsts: Vec<usize> = older.iter().enumerate().filter(|(_, r)| r["kind"] == COMMENT).map(|(i, _)| i).collect();
        let from = if history == 0 { None } else { firsts.get(firsts.len().saturating_sub(history)) };
        older.drain(..from.map_or(older.len(), |f| *f));
        Ok(json!({"open": now, "closed": older}))
    }
    /// 看板ごとの(いまの回のコメント数・相手が書いた未読の数)
    pub fn comment_counts(&self, line: &str, side: &str) -> Done<Vec<(String, i64, i64)>> {
        let sql = format!("SELECT c.mgmt_no, COUNT(*) AS n, SUM(CASE WHEN c.side <> ? AND c.id > COALESCE(r.read_id, 0) AND NOT ({READ_BY_SIDE}) THEN 1 ELSE 0 END) AS u \
                           FROM kanban_comment c LEFT JOIN comment_read r ON r.line = c.line AND r.mgmt_no = c.mgmt_no WHERE c.line = ? AND {OPEN_COMMENT} GROUP BY c.mgmt_no");
        Ok(rows(&self.conn(), &sql, &[side, side, line])?.iter().map(|r| (txt(r, "mgmt_no"), num(r, "n"), num(r, "u"))).collect())
    }
    pub fn unsent_comment_counts(&self, line: &str) -> Done<HashMap<String, i64>> {
        let sql = format!("SELECT c.mgmt_no, COUNT(*) AS n FROM kanban_comment c WHERE c.line = ? AND c.sent = 0 AND {OPEN_COMMENT} GROUP BY c.mgmt_no");
        Ok(rows(&self.conn(), &sql, &[line])?.iter().map(|r| (txt(r, "mgmt_no"), num(r, "n"))).collect())
    }
    /// 開いた。`share` があれば、同じ側のほかの端末にも知らせる(印を積んだら真)
    pub fn mark_comments_read(&self, line: &str, no: &str, share: &str) -> Done<bool> {
        let last = number(&self.conn(), "SELECT MAX(id) FROM kanban_comment WHERE line = ? AND mgmt_no = ? AND kind = ?", &texts(&[line, no, COMMENT]))?;
        if last == 0 {
            return Ok(false);
        }
        let now = self.stamp();
        self.write("mark_comments_read", |c| {
            mark_read(c, line, no, last)?;
            self.share_read(c, line, no, share, &now)
        })
    }
    fn share_read(&self, c: &Connection, line: &str, no: &str, side: &str, now: &str) -> Done<bool> {
        if side.is_empty() {
            return Ok(false);
        }
        let from = format!("FROM kanban_comment c WHERE c.line = ? AND c.mgmt_no = ? AND c.side <> ? AND {OPEN_COMMENT}");
        let uids: Vec<String> = rows(c, &format!("SELECT c.uid {from} ORDER BY c.id"), &[line, no, side])?.iter().map(|r| txt(r, "uid")).collect();
        if uids.is_empty() || number(c, &format!("SELECT COUNT(*) {from} AND NOT ({READ_BY_SIDE})"), &texts(&[line, no, side, side]))? == 0 {
            return Ok(false);
        }
        exec(c, ADD_COMMENT, &texts(&[&(self.source.uid)(), now, line, no, READ, side, &self.host, &uids.join(" ")]))?;
        Ok(true)
    }
    /// 共有DB にあるはずのコメント(消えたら、手元からも消す候補)
    pub fn delivered_comment_ids(&self, lines: &[String]) -> Done<HashSet<i64>> {
        let marks = vec!["?"; lines.len()].join(", ");
        let given: Vec<Value> = lines.iter().map(|l| l.as_str().into()).collect();
        Ok(rows_with(&self.conn(), &format!("SELECT id FROM kanban_comment WHERE sent = 1 AND line IN ({marks})"), &given)?.iter().map(|r| num(r, "id")).collect())
    }
    pub fn prune_comments(&self, candidates: &HashSet<i64>, on_shared: &HashSet<String>) -> Done<usize> {
        let sent = rows(&self.conn(), "SELECT id, uid FROM kanban_comment WHERE sent = 1", &[])?;
        let gone: Vec<i64> = sent.iter().filter(|r| candidates.contains(&num(r, "id")) && !on_shared.contains(&txt(r, "uid"))).map(|r| num(r, "id")).collect();
        if !gone.is_empty() {
            self.write("prune_comments", |c| gone.iter().try_for_each(|id| exec(c, "DELETE FROM kanban_comment WHERE id = ? AND sent = 1", &[(*id).into()]).map(|_| ())))?;
        }
        Ok(gone.len())
    }
    /// 共有DB のコメントを足す(同じ ID は1回だけ)。列は uid・at・line・mgmt_no・kind・side・host・body
    pub fn merge_comments(&self, list: &[Vec<String>]) -> Done<()> {
        if list.is_empty() {
            return Ok(());
        }
        self.write("merge_comments", |c| list.iter().try_for_each(|r| exec(
            c, "INSERT OR IGNORE INTO kanban_comment(uid, at, line, mgmt_no, kind, side, host, body, sent) VALUES(?,?,?,?,?,?,?,?,1)",
            &r.iter().map(|v| v.as_str().into()).collect::<Vec<_>>()).map(|_| ())))
    }

    // ---------------------------------------------------------------- 接続先
    /// 接続先が変わっていたら、前の接続先の看板・コメントを手元から片付ける(送っていなかったものは、新しい接続先へは送らない)
    pub fn adopt_source(&self, path: &str) -> Done<()> {
        if source_key(path).is_empty() {
            return Ok(());
        }
        let known = self.get_meta(DATA_SOURCE)?;
        let before = if known.is_empty() { self.get_meta("last_import_source")? } else { known.clone() };
        if before.is_empty() || source_key(&before) == source_key(path) {
            return if known.is_empty() { self.set_meta(DATA_SOURCE, path) } else { Ok(()) };
        }
        let (dirty, held) = self.write("adopt_source", |c| {
            let all: Vec<Kept> = rows(c, "SELECT * FROM kanban_item", &[])?.iter().map(to_kept).collect();
            let mut dirty = Vec::new();
            for k in all.iter().filter(|k| k.dirty) {
                drop_events(c, &k.item.line, &k.item.mgmt_no, &k.base)?;
                dirty.push((k.item.line.clone(), Notice::from(k)));
            }
            let held: Vec<(String, Notice)> = rows(c, "SELECT line, mgmt_no, body FROM kanban_comment WHERE sent = 0 AND kind = ? ORDER BY id", &[COMMENT])?.iter().map(|r| {
                let (line, no, body) = (txt(r, "line"), txt(r, "mgmt_no"), txt(r, "body"));
                let item = all.iter().find(|k| k.item.line == line && k.item.mgmt_no == no).map(|k| k.item.clone()).unwrap_or_default();
                let short = head(&body, 30);
                let what = format!("コメント「{short}{}」", if short.len() < body.len() { "…" } else { "" });
                (line, Notice { no, material: item.material, size: item.size, what })
            }).collect();
            for table in ["kanban_comment", "comment_read", "kanban_item", "line_source", "line_status"] {
                exec(c, &format!("DELETE FROM {table}"), &[])?;
            }
            put_meta(c, DATA_SOURCE, path)?;
            for key in ["last_import_at", "last_import_problem", "missing_line_tables", "undelivered_since", "undelivered_why"] {
                put_meta(c, key, "")?;
            }
            Ok((dirty, held))
        })?;
        log::warn(NAME, &format!("接続先が変わったので、前の接続先の看板・コメントを手元から片付けました: {before} → {path}(前の接続先へ送っていなかった操作 {} 件・コメント {} 件は新しい接続先へは送りません)",
                                 dirty.len(), held.len()));
        let mut by_line: Vec<(String, Vec<Notice>)> = Vec::new();
        for (line, notice) in dirty.into_iter().chain(held) {
            match by_line.iter_mut().find(|(l, _)| *l == line) {
                Some((_, list)) => list.push(notice),
                None => by_line.push((line, vec![notice])),
            }
        }
        by_line.into_iter().try_for_each(|(line, list)| self.remember_dropped(&line, list.into_iter(), "switched"))
    }

    fn log(&self, c: &Connection, line: &str, no: &str, operation: &str, detail: &str) -> Done<()> {
        exec(c, "INSERT INTO operation_log(at, line, mgmt_no, operation, detail, host) VALUES(?,?,?,?,?,?)", &texts(&[&self.stamp(), line, no, operation, detail, &self.host])).map(|_| ())
    }
}

/// 送れた1行と、送った値
pub struct Sent {
    pub line: String,
    pub no: String,
    pub rev: i64,
    pub values: Vec<(&'static str, String)>,
}

/// 送っていない操作の無い行を、共有DB の値にそろえる。変わらなければ、版も進めない
fn refresh(c: &Connection, line: &str, no: &str, order: i64, row: &KanbanItem, kept: &Kept, now: &str) -> Done<bool> {
    if order == kept.item.row_order && INCOMING.iter().all(|f| kept.item.get(f) == row.get(f)) {
        return Ok(false);
    }
    let sets: String = INCOMING.iter().map(|f| format!("{f} = ?, ")).collect();
    let mut values: Vec<Value> = INCOMING.iter().map(|f| row.get(f).into()).collect();
    values.extend([order.into(), next_rev(c)?.into(), now.into(), "import".into(), line.into(), no.into()]);
    exec(c, &format!("UPDATE kanban_item SET {sets}row_order = ?, rev = ?, updated_at = ?, updated_by = ?, {CLEAN} WHERE line = ? AND mgmt_no = ?"), &values)?;
    Ok(true)
}

/// 送っていない欄(`mine`)は触らず、ほかの欄だけを共有DB の値にする
#[allow(clippy::too_many_arguments)]
fn protect(c: &Connection, line: &str, no: &str, order: i64, row: &KanbanItem, kept: &Kept, mine: &[&str], now: &str) -> Done<()> {
    let mut fields = vec!["material", "size", "permanent"];
    if !mine.is_empty() {
        fields.extend(STATES.iter().filter(|f| !mine.contains(f)));
    }
    let mut sets: String = fields.iter().map(|f| format!("{f} = ?, ")).collect();
    let mut values: Vec<Value> = fields.iter().map(|f| row.get(f).into()).collect();
    sets.push_str("row_order = ?");
    values.push(order.into());
    if kept.item.row_order != order || fields.iter().any(|f| kept.item.get(f) != row.get(f)) {
        sets.push_str(", rev = ?, updated_at = ?, updated_by = ?");
        values.extend([next_rev(c)?.into(), now.into(), "import".into()]);
    }
    values.extend([line.into(), no.into()]);
    exec(c, &format!("UPDATE kanban_item SET {sets} WHERE line = ? AND mgmt_no = ?"), &values).map(|_| ())
}
