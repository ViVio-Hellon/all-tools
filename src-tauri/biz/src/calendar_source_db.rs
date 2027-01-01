//! カレンダーの取り込み元・保存先の開き方(土2。元: `tools/calendar/calendar_app/dbkit/source_db.py`)。
//!
//! 日報(`source_db`)とは**決まりが違う**: まず共有のファイルを直に開き、開けないときだけ手元へ写す。
//! 合わせると今の動きが変わるので、分けたままにしてある。`to_uri` は要らない(開くときの印で指定する)

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, OpenFlags};

use crate::log;
use crate::pynum::Value;
use crate::pyos::{self, abspath, file_name, with_suffix};
use crate::pystr::casefold;
use crate::source_db::{copy_side, looks_like_sqlite, names, Pairs, SIDECARS, SUFFIXES};
use crate::sqlite_toolkit::{error_text, run, select_text, Row};

const NAME: &str = "calendar.source_db";
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_MAX_RETRY: u32 = 3;
pub const RETRY_WAIT_SEC: f64 = 1.0;
pub const WAY_URI: &str = "URI";
pub const WAY_PLAIN: &str = "素のパス";
pub const WAY_COPY: &str = "手元への写し";

#[derive(Debug, Clone, PartialEq)]
pub enum SourceError {
    Failed(String),
    /// 共有フォルダを読めない(無いとは言い切れない)
    Unreadable(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Failed(t) | Self::Unreadable(t)) = self;
        f.write_str(t)
    }
}

pub type Source<T> = Result<T, SourceError>;

fn failed(text: impl Into<String>) -> SourceError {
    SourceError::Failed(text.into())
}

/// 中身が変わったかの目印(本体と WAL の大きさ・更新時刻)
pub type Stamp = Vec<(u64, SystemTime)>;

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let one = |p: &Path| std::fs::metadata(p).and_then(|m| Ok((m.len(), m.modified()?)));
    let mut marks = vec![one(path)?];
    marks.extend(one(&with_suffix(path, "-wal")).ok());
    Ok(marks)
}

fn has(message: &str, words: &[&str]) -> bool {
    let m = message.to_lowercase();
    words.iter().any(|w| m.contains(w))
}
pub fn is_lock_error(message: &str) -> bool {
    has(message, &["locked", "busy"])
}
pub fn is_duplicate_error(message: &str) -> bool {
    has(message, &["unique", "constraint failed"])
}
pub fn is_missing_column_error(message: &str) -> bool {
    has(message, &["no such column", "has no column"])
}
pub fn is_missing_table_error(message: &str) -> bool {
    has(message, &["no such table"])
}
/// 少し待てば通る見込みがある
pub fn is_transient_error(message: &str) -> bool {
    is_lock_error(message) || is_missing_table_error(message) || has(message, &["disk i/o error", "unable to open"])
}

/// `"` の入った名前は断る(日報は `""` にして通す)
pub fn quote_identifier(name: &str) -> Source<String> {
    if name.contains('"') {
        return Err(failed(format!("識別子に \" は使えません: {name}")));
    }
    Ok(format!("\"{name}\""))
}

pub type Built = (String, Vec<Value>);

fn list(values: Pairs, tail: &str, join: &str) -> Source<String> {
    let each: Source<Vec<String>> = values.iter().map(|(c, _)| Ok(quote_identifier(c)? + tail)).collect();
    Ok(each?.join(join))
}
fn args(parts: &[Pairs]) -> Vec<Value> {
    parts.iter().flat_map(|p| p.iter().map(|(_, v)| v.clone())).collect()
}

pub fn build_insert(table: &str, values: Pairs) -> Source<Built> {
    let cols = list(values, "", ", ")?;
    let marks = vec!["?"; values.len()].join(", ");
    Ok((format!("INSERT INTO {} ({cols}) VALUES ({marks})", quote_identifier(table)?), args(&[values])))
}

pub fn build_update(table: &str, values: Pairs, target: Pairs) -> Source<Built> {
    if target.is_empty() {
        return Err(failed("WHERE の無い UPDATE は実行できません"));
    }
    let (sets, conds) = (list(values, " = ?", ", ")?, list(target, " = ?", " AND ")?);
    Ok((format!("UPDATE {} SET {sets} WHERE {conds}", quote_identifier(table)?), args(&[values, target])))
}

fn no_delete_all(target: Pairs) -> Source<()> {
    if target.is_empty() { Err(failed("WHERE の無い DELETE は実行できません")) } else { Ok(()) }
}

pub fn build_delete(table: &str, target: Pairs) -> Source<Built> {
    no_delete_all(target)?;
    let conds = list(target, " = ?", " AND ")?;
    Ok((format!("DELETE FROM {} WHERE {conds}", quote_identifier(table)?), args(&[target])))
}

/// 同じ中身の行がいくつあっても、1行だけ消す
pub fn build_delete_one(table: &str, target: Pairs) -> Source<Built> {
    no_delete_all(target)?;
    let (name, conds) = (quote_identifier(table)?, list(target, " = ?", " AND ")?);
    Ok((format!("DELETE FROM {name} WHERE rowid IN (SELECT rowid FROM {name} WHERE {conds} LIMIT 1)"), args(&[target])))
}

// ------------------------------------------------------------------ 開く
pub struct SourceConnection {
    conn: Connection,
    pub path: PathBuf,
    pub read_only: bool,
    pub way: &'static str,
    /// ロックに当たったときに待つ長さ(試験で縮める)
    pub wait_sec: f64,
}

/// 読むだけ(`read_only`)か、書き戻しも
pub fn connect(path: &Path, read_only: bool) -> Source<SourceConnection> {
    let (conn, way) = open(path, read_only, &mut Vec::new())?;
    Ok(SourceConnection { conn, path: path.into(), read_only, way, wait_sec: RETRY_WAIT_SEC })
}

fn open(path: &Path, read_only: bool, attempts: &mut Vec<(&'static str, String)>) -> Source<(Connection, &'static str)> {
    if !path.exists() {
        return Err(failed(format!("ファイルが見つかりません: {}", path.display())));
    }
    let full = abspath(path);
    type Way = fn(&Path, bool) -> Result<Connection, String>;
    let mut ways: Vec<(&'static str, Way)> = vec![(WAY_URI, try_strict), (WAY_PLAIN, try_plain)];
    if read_only {
        ways.push((WAY_COPY, |p, _| try_copy(p)));
    }
    for (name, way) in ways {
        match way(&full, read_only) {
            Ok(conn) => {
                attempts.push((name, String::new()));
                if name != WAY_URI {
                    log::warn(NAME, &format!("{} は {name} で開きました", file_name(path)));
                }
                return Ok((conn, name));
            }
            Err(why) => attempts.push((name, why)),
        }
    }
    let reasons: Vec<String> = attempts.iter().filter(|(_, w)| !w.is_empty()).map(|(n, w)| format!("{n}: {w}")).collect();
    Err(failed(format!("{} を開けませんでした: {}", file_name(path), reasons.join(" / "))))
}

fn open_with(path: &Path, flags: OpenFlags, read_only: bool) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // 引けることまで確かめる(開くだけではファイルに触らない)
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
    if read_only {
        conn.pragma_update(None, "query_only", 1)?;
    } else {
        let mode: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("delete") {
            log::warn(NAME, &format!("journal_mode を delete にできませんでした (いま {})", mode.to_lowercase()));
        }
    }
    Ok(conn)
}

fn journal(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))
}

fn try_strict(full: &Path, read_only: bool) -> Result<Connection, String> {
    let flags = if read_only { OpenFlags::SQLITE_OPEN_READ_ONLY } else { OpenFlags::SQLITE_OPEN_READ_WRITE };
    let conn = open_with(full, flags, read_only).map_err(|e| error_text(&e))?;
    if read_only && journal(&conn).map_err(|e| error_text(&e))?.eq_ignore_ascii_case("wal") {
        return Err("WAL の DB は読むだけでは開かない(付き添いが残る)".into());
    }
    Ok(conn)
}

fn try_plain(full: &Path, read_only: bool) -> Result<Connection, String> {
    if !read_only && !full.exists() {
        return Err(format!("ファイルが見つかりません(開く直前に見えなくなりました): {}", full.display()));
    }
    open_with(full, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE, read_only).map_err(|e| error_text(&e))
}

type Copies = HashMap<PathBuf, (Stamp, PathBuf)>;
static COPIES: LazyLock<Mutex<(Option<PathBuf>, Copies)>> = LazyLock::new(Mutex::default);

fn try_copy(full: &Path) -> Result<Connection, String> {
    let copy = copy_of(full).map_err(|e| pyos::open_text(&e, full))?;
    open_with(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY, true).map_err(|e| error_text(&e))
}

fn copy_of(full: &Path) -> io::Result<PathBuf> {
    let marks = stamp(full)?;
    let mut held = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, p)) = held.1.get(full) {
        if *s == marks && p.exists() {
            return Ok(p.clone());
        }
    }
    let root = match &held.0 {
        Some(d) => d.clone(),
        None => {
            let d = std::env::temp_dir().join(format!("source_db_copy_{}", pyos::unique()));
            std::fs::create_dir(&d)?;
            held.0.insert(d).clone()
        }
    };
    let ext = full.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    let copy = root.join(format!("{}{ext}", pyos::unique()));
    for extra in SIDECARS {
        let side = with_suffix(full, extra);
        if side.exists() {
            copy_side(&side, &with_suffix(&copy, extra))?;
        }
    }
    std::fs::copy(full, &copy)?;
    held.1.insert(full.into(), (marks, copy.clone()));
    log::info(NAME, &format!("共有の上で開けないので手元へ写しました: {} → {}", full.display(), copy.display()));
    Ok(copy)
}

/// 写しを片付ける(アプリが終わるときに呼ぶ。Python は atexit)
pub fn cleanup() {
    let mut held = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    held.1.clear();
    if let Some(dir) = held.0.take() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

const LISTED: &str = "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name";

impl SourceConnection {
    fn retry<T>(&self, sql: &str, max_retry: Option<u32>, mut work: impl FnMut() -> Result<T, String>) -> Source<T> {
        let mut attempt = 0;
        loop {
            match work() {
                Ok(v) => return Ok(v),
                Err(e) if is_lock_error(&e) && attempt < max_retry.unwrap_or(DEFAULT_MAX_RETRY) => {
                    attempt += 1;
                    let wait = self.wait_sec * attempt as f64;
                    log::info(NAME, &format!("取り込み元がロック中。{attempt} 回目の再試行まで {wait:.0} 秒待機"));
                    std::thread::sleep(Duration::from_secs_f64(wait));
                }
                Err(e) => {
                    log::warn(NAME, &format!("取り込み元への問い合わせに失敗: {e} / {sql}"));
                    return Err(failed(e));
                }
            }
        }
    }

    fn writable(&self) -> Source<()> {
        if self.read_only { Err(failed("読み取り専用で開いた接続では更新できません")) } else { Ok(()) }
    }

    pub fn query(&self, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        self.retry(sql, None, || select_text(&self.conn, sql, params))
    }

    pub fn execute(&self, sql: &str, params: &[Value]) -> Source<i64> {
        self.writable()?;
        self.retry(sql, None, || run(&self.conn, sql, params).map_err(|e| error_text(&e)))
    }

    pub fn insert(&self, table: &str, values: Pairs) -> Source<i64> {
        let (sql, params) = build_insert(table, values)?;
        let done = self.execute(&sql, &params);
        #[cfg(test)]
        let done = lost::reply(table, done);
        done
    }
    pub fn update(&self, table: &str, values: Pairs, target: Pairs) -> Source<i64> {
        let (sql, params) = build_update(table, values, target)?;
        self.execute(&sql, &params)
    }
    pub fn delete(&self, table: &str, target: Pairs) -> Source<i64> {
        let (sql, params) = build_delete(table, target)?;
        self.execute(&sql, &params)
    }

    /// `exists_sql` の数が 0 のときだけ入れる(確かめると入れるを1つにまとめる)
    pub fn insert_unless(&self, table: &str, values: Pairs, exists_sql: &str, exists_params: &[Value]) -> Source<bool> {
        self.writable()?;
        let (sql, params) = build_insert(table, values)?;
        let done = self.retry(&sql, None, || {
            let step = |sql: &str| self.conn.execute_batch(sql).map_err(|e| error_text(&e));
            step("BEGIN IMMEDIATE")?;
            let done = select_text(&self.conn, exists_sql, exists_params).and_then(|rows| {
                let there = rows.first().and_then(|r| r.0.first()).is_some_and(|(_, v)| match v {
                    Value::Int(n) => *n > 0,
                    Value::Float(x) => *x as i64 > 0,
                    _ => false,
                });
                if there {
                    return Ok(false);
                }
                run(&self.conn, &sql, &params).map(|_| true).map_err(|e| error_text(&e))
            });
            match done {
                Ok(true) => step("COMMIT").map(|()| true),
                other => {
                    let _ = step("ROLLBACK");
                    other
                }
            }
        });
        #[cfg(test)]
        let done = if matches!(done, Ok(false)) { done } else { lost::reply(table, done) };
        done
    }

    /// 同じ時点の中身を続けて読む
    pub fn reading<T>(&self, work: impl FnOnce(&Self) -> T) -> T {
        if let Err(e) = self.conn.execute_batch("BEGIN") {
            log::info(NAME, &format!("まとめ読みを始められませんでした(1文ずつ読みます): {}", error_text(&e)));
            return work(self);
        }
        let out = work(self);
        let _ = self.conn.execute_batch("ROLLBACK");
        out
    }

    pub fn table_names(&self) -> Source<Vec<String>> {
        self.retry(LISTED, None, || names(&self.conn, LISTED))
    }
    fn there(&self, kinds: &str, name: &str) -> Source<bool> {
        Ok(!self.query(&format!("SELECT 1 FROM sqlite_master WHERE type IN ({kinds}) AND name=?"), &[name.into()])?.is_empty())
    }
    pub fn has_table(&self, table: &str) -> Source<bool> {
        self.there("'table','view'", table)
    }
    pub fn has_index(&self, name: &str) -> Source<bool> {
        self.there("'index'", name)
    }
    pub fn columns(&self, table: &str) -> Source<Vec<String>> {
        let sql = format!("PRAGMA table_info({})", quote_identifier(table)?);
        self.retry(&sql, None, || names(&self.conn, &sql))
    }
}

/// 共有へ書けたあとの返事を失わせる(試験だけ)
#[cfg(test)]
pub mod lost {
    use super::{failed, Source};
    use std::cell::RefCell;

    thread_local! {
        /// 失わせる残りの回数と、そのときの言い方
        static LEFT: RefCell<(usize, &'static str)> = const { RefCell::new((0, "")) };
    }

    pub fn set(times: usize, message: &'static str) {
        LEFT.set((times, message));
    }
    pub fn left() -> usize {
        LEFT.with_borrow(|l| l.0)
    }
    /// 端末一覧への書き込みは数えない
    pub fn reply<T>(table: &str, done: Source<T>) -> Source<T> {
        LEFT.with_borrow_mut(|l| {
            if done.is_err() || l.0 == 0 || !["休み管理", "削除履歴"].contains(&table) {
                return done;
            }
            l.0 -= 1;
            Err(failed(l.1))
        })
    }
}

// ------------------------------------------------------------------ 探す(読めない ≠ 無い)
/// 名前の拡張子(小文字)。Python の `Path(name).suffix.lower()`
fn is_source(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| SUFFIXES.contains(&format!(".{}", e.to_string_lossy().to_lowercase()).as_str()))
}

fn scan(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(folder)? {
        let (e, name) = e.map(|e| { let n = e.file_name().to_string_lossy().into_owned(); (e, n) })?;
        if is_source(&name) && e.path().is_file() {
            found.push((name.to_lowercase(), e.path()));
        }
    }
    found.sort();
    Ok(found.into_iter().map(|(_, p)| p).collect())
}

pub fn list_source_files(directory: &Path) -> Vec<PathBuf> {
    if directory.as_os_str().is_empty() { Vec::new() } else { scan(directory).unwrap_or_default() }
}

pub fn unreadable_message(place: &Path, why: &str) -> String {
    format!("共有フォルダを読めませんでした({})。少しして自動でやり直します。\
             続くときは共有フォルダとネットワークを確かめてください。({why})", place.display())
}

fn unreadable(place: &Path, e: &io::Error, at: &Path) -> SourceError {
    SourceError::Unreadable(unreadable_message(place, &pyos::error_text(e, at)))
}

/// 一覧まで見て、無いと言い切れるか
pub fn confirmed_absent(path: &Path) -> bool {
    let mut child = path;
    while let Some(parent) = child.parent() {
        let here = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
        match std::fs::read_dir(here).and_then(|d| d.map(|e| e.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()) {
            Ok(names) => {
                let wanted = casefold(&file_name(child));
                return names.iter().all(|n| casefold(&n.to_string_lossy()) != wanted);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => child = parent,
            Err(_) => return false,
        }
    }
    false
}

pub fn list_source_files_checked(folder: &Path) -> Source<Vec<PathBuf>> {
    match scan(folder) {
        Ok(found) => Ok(found),
        Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_absent(folder) => Ok(Vec::new()),
        Err(e) => Err(unreadable(folder, &e, folder)),
    }
}

/// あればその道、無いと確かめたら None、確かめられなければ断る
pub fn file_checked(target: &Path) -> Source<Option<PathBuf>> {
    match std::fs::metadata(target) {
        Ok(_) => Ok(Some(target.into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_absent(target) => Ok(None),
        Err(e) => Err(unreadable(target.parent().unwrap_or(target), &e, target)),
    }
}

/// 名前(拡張子は見ない・大文字小文字を区別しない)で探す
pub fn find(directory: &Path, name: &str, checked: bool) -> Source<Option<PathBuf>> {
    if directory.as_os_str().is_empty() {
        return Ok(None);
    }
    let stem = |p: &Path| p.file_stem().map_or_else(String::new, |s| casefold(&s.to_string_lossy()));
    let listed = if checked { list_source_files_checked(directory)? } else { list_source_files(directory) };
    let wanted = stem(Path::new(name));
    Ok(listed.into_iter().find(|p| stem(p) == wanted))
}

// ------------------------------------------------------------------ なぜ開けないか
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub path: Option<PathBuf>,
    pub ok: bool,
    pub size: u64,
    pub is_sqlite: bool,
    pub journal: String,
    pub opened_by: String,
    pub tables: Vec<String>,
    pub sidecars: Vec<String>,
    pub attempts: Vec<(&'static str, String)>,
    pub error: String,
}

fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Probe {
    pub fn describe(&self) -> String {
        if self.path.is_none() {
            return if self.error.is_empty() { "見つかりません".into() } else { format!("読めません: {}", self.error) };
        }
        if !self.ok {
            return format!("開けません: {}", self.error);
        }
        let mut text = format!("開けました ({}表 / {} バイト)", self.tables.len(), commas(self.size));
        if !self.opened_by.is_empty() && self.opened_by != WAY_URI {
            text += &format!(" ※{}で開きました", self.opened_by);
        }
        if self.journal.eq_ignore_ascii_case("wal") {
            text += " ※WAL のため共有では開けないことがあります";
        }
        text
    }

    pub fn hint(&self) -> &'static str {
        if self.ok || self.path.is_none() {
            return "";
        }
        if !self.is_sqlite {
            return "sqlite3 のファイルではないようです。変換ツール (tools/convert_accdb.py) で .accdb から作り直してください。";
        }
        if self.sidecars.iter().any(|s| s.contains("-wal")) {
            return "WAL で作られています。共有フォルダでは開けないので、手元で `PRAGMA journal_mode=DELETE;` を実行してから置き直してください。";
        }
        "他の端末が開いたままになっていないか確認してください。"
    }
}

pub fn probe(path: Option<&Path>) -> Probe {
    let mut out = Probe { path: path.map(Into::into), ..Default::default() };
    let Some(path) = path else {
        return out;
    };
    match std::fs::metadata(path) {
        Ok(m) => out.size = m.len(),
        Err(e) => {
            out.error = pyos::error_text(&e, path);
            return out;
        }
    }
    out.is_sqlite = looks_like_sqlite(path);
    out.sidecars = SIDECARS.iter().filter(|e| with_suffix(path, e).exists()).map(|e| e.to_string()).collect();
    match open(path, true, &mut out.attempts) {
        Err(e) => out.error = e.to_string(),
        Ok((conn, way)) => {
            out.opened_by = way.into();
            match names(&conn, LISTED).and_then(|t| Ok((t, journal(&conn).map_err(|e| error_text(&e))?))) {
                Ok((tables, mode)) => (out.tables, out.journal, out.ok) = (tables, mode, true),
                Err(e) => out.error = e,
            }
        }
    }
    out
}

// ------------------------------------------------------------------ 控え
pub const BACKUP_MIN_INTERVAL: Duration = Duration::from_secs(300);

/// 書く前の控えを取る人(前に取った時刻を覚える)
#[derive(Default)]
pub struct Backups(HashMap<PathBuf, (Instant, PathBuf)>);

impl Backups {
    /// 控え `<名前>_<日時>` を取って道を返す。`keep` 本を超えた古いものは消す。取れなければ None
    pub fn backup(&mut self, path: &Path, folder: &Path, keep: usize, min_interval: Duration) -> Option<PathBuf> {
        if let Some((at, last)) = self.0.get(path) {
            if at.elapsed() < min_interval && last.exists() {
                return Some(last.clone());
            }
        }
        let part = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
        let stem = part(path.file_stem()).unwrap_or_default();
        let ext = part(path.extension()).map_or_else(String::new, |e| format!(".{e}"));
        let take = || -> io::Result<PathBuf> {
            std::fs::create_dir_all(folder)?;
            let now = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
            let mut target = folder.join(format!("{stem}_{now}{ext}"));
            let mut serial = 2;
            while target.exists() {
                target = folder.join(format!("{stem}_{now}-{serial}{ext}"));
                serial += 1;
            }
            if let Err(e) = consistent(path, &target) {
                log::info(NAME, &format!("控えを sqlite3 の写し取りで作れませんでした(丸写しにします): {}", error_text(&e)));
                pyos::unlink(&target)?;
                std::fs::copy(path, &target)?;
            }
            Ok(target)
        };
        let target = match take() {
            Ok(t) => t,
            Err(e) => {
                log::warn(NAME, &format!("控えを取れませんでした: {}", pyos::open_text(&e, path)));
                return None;
            }
        };
        self.0.insert(path.into(), (Instant::now(), target.clone()));
        let mut olds: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| { let n = file_name(p); n.starts_with(&format!("{stem}_")) && n.ends_with(&ext) }).collect();
        olds.sort();
        for old in &olds[..olds.len().saturating_sub(keep)] {
            let _ = std::fs::remove_file(old);
        }
        log::info(NAME, &format!("控えを取りました: {}", target.display()));
        Some(target)
    }
}

fn consistent(path: &Path, target: &Path) -> rusqlite::Result<()> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(BUSY_TIMEOUT)?;
    let mut copy = Connection::open(target)?;
    let work = rusqlite::backup::Backup::new(&source, &mut copy)?;
    work.run_to_completion(1000, Duration::ZERO, None)
}
