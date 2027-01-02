//! 共有の DB の置き場所・開き方・書き方と、タブ表示権限の表。元: `portal/shared_db.py`

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Map, Value as J};

use super::rules::{flag, TABLE};
use super::settings::{self, Settings};
use super::Stop;
use crate::log;
use crate::pyjson::{py_str, text_or_empty, truthy};
use crate::pynum::{strip, Value};
use crate::pyos;
use crate::remote_stop::Env;
use crate::sqlite_toolkit::{error_text, select_text, Row};

const NAME: &str = "portal.shared_db";
const DEFAULT_NAME: &str = "梱包資材マスタ.sqlite3";
const BUSY: Duration = Duration::from_secs(10);
pub const REACH: Duration = Duration::from_secs(8);
pub const ROW_KEY: &str = "__行";
pub const EDITABLE: [&str; 6] = ["ログインID", "PC名", "表示タブ", "既定タブ", "有効", "備考"];
const COLUMNS: [(&str, &str); 7] = [
    ("管理番号", "INTEGER PRIMARY KEY AUTOINCREMENT"), ("ログインID", "TEXT DEFAULT ''"), ("PC名", "TEXT DEFAULT ''"), ("表示タブ", "TEXT DEFAULT ''"),
    ("既定タブ", "TEXT DEFAULT ''"), ("有効", "INTEGER DEFAULT 1"), ("備考", "TEXT DEFAULT ''"),
];

/// 断り(画面が見分ける字と、文)
#[derive(Debug, Clone)]
pub struct SourceError {
    pub code: &'static str,
    pub text: String,
}

pub type Source<T> = Result<T, SourceError>;
pub type Cells = Map<String, J>;

pub fn no<T>(code: &'static str, text: impl Into<String>) -> Source<T> {
    Err(SourceError { code, text: text.into() })
}

/// 表の行の途中の失敗。SQLite の言い方か、断り
pub enum Fault {
    Sql(String),
    Said(SourceError),
}

impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Self {
        Fault::Sql(error_text(&e))
    }
}
impl From<String> for Fault {
    fn from(e: String) -> Self {
        Fault::Sql(e)
    }
}

pub fn said<T>(code: &'static str, text: &str) -> Result<T, Fault> {
    Err(Fault::Said(SourceError { code, text: text.into() }))
}

/// 共有の DB の場所
pub struct Location {
    pub folder: String,
    pub name: String,
    pub origin: &'static str,
}

impl Location {
    pub fn path(&self) -> PathBuf {
        pyos::plain(&self.folder).join(&self.name)
    }
}

/// 置き場所の決め方(大設定 → 環境変数 → 既定)
pub struct Places {
    pub settings: Arc<Settings>,
    pub env: Env,
    pub default_folder: String,
}

impl Places {
    fn env(&self, name: &str) -> String {
        strip(&(self.env)(name).unwrap_or_default()).into()
    }

    /// 大設定で決めた(フォルダ, ファイル名)
    pub fn configured(data: &settings::Values) -> (String, String) {
        let text = |key: &str| strip(&data.get(key).map_or_else(String::new, text_or_empty)).to_string();
        (text(settings::SHARED_DIR), text(settings::SHARED_NAME))
    }

    pub fn fallback(&self) -> (String, String) {
        let or = |name: &str, other: &str| Some(self.env(name)).filter(|t| !t.is_empty()).unwrap_or_else(|| other.into());
        (or("ALLTOOLS_SHARED_DB_DIR", &self.default_folder), or("ALLTOOLS_SHARED_DB_NAME", DEFAULT_NAME))
    }

    fn of(&self, data: &settings::Values) -> Location {
        let ((folder, name), (other_folder, other_name)) = (Self::configured(data), self.fallback());
        let origin = if !folder.is_empty() { "大設定" } else if self.env("ALLTOOLS_SHARED_DB_DIR").is_empty() { "既定" } else { "環境変数" };
        let or = |a: String, b| if a.is_empty() { b } else { a };
        Location { folder: or(folder, other_folder), name: or(name, other_name), origin }
    }

    /// 見せるだけの所(設定を読めなければ既定)
    pub fn shown(&self) -> Location {
        self.of(&self.settings.load())
    }

    /// 読み書きに使う場所。設定を読めなければ断る(別の場所の DB を触らない)
    pub fn path(&self) -> Source<PathBuf> {
        self.settings.checked().map(|d| self.of(&d).path()).or_else(|e: Stop| no("settings_unreadable", e.text()))
    }

    pub fn folder(&self) -> Source<PathBuf> {
        self.settings.checked().map(|d| pyos::plain(&self.of(&d).folder)).or_else(|e: Stop| no("settings_unreadable", e.text()))
    }
}

fn try_open(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(BUSY)?;
    conn.query_row("SELECT count(*) FROM (SELECT 1 FROM sqlite_master LIMIT 1)", [], |_| Ok(()))?;
    Ok(conn)
}

/// 共有の DB を開く。**無いファイルは作らない**
pub fn connect(path: &Path, read_only: bool) -> Source<Connection> {
    if !path.is_file() {
        return no("no_source", format!("共有の DB が見つかりません: {}", path.display()));
    }
    let (ro, rw) = (OpenFlags::SQLITE_OPEN_READ_ONLY, OpenFlags::SQLITE_OPEN_READ_WRITE);
    let strict = || {
        let conn = try_open(path, if read_only { ro } else { rw })?;
        let wal = read_only && conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?.eq_ignore_ascii_case("wal");
        if !wal {
            return Ok(conn);
        }
        drop(conn); // WAL の DB を読むだけで開くと付き添いのファイルが残る
        let conn = try_open(path, rw)?;
        conn.execute_batch("PRAGMA query_only = ON")?;
        Ok(conn)
    };
    let mut last = String::new();
    for (way, plain) in [("URI", false), ("パス", true)] {
        if plain && !path.is_file() {
            return no("no_source", format!("共有の DB が見えなくなりました: {}({last})", path.display()));
        }
        match if plain { try_open(path, rw | OpenFlags::SQLITE_OPEN_CREATE) } else { strict() } {
            Ok(conn) => return Ok(conn),
            Err(e) => last = error_text(&e),
        }
        log::info(NAME, &format!("共有の DB を開けませんでした({way}): {last}"));
    }
    no("open_failed", format!("共有の DB を開けません: {}({last})", path.display()))
}

/// 届くか(切れた共有で画面を待たせない)
pub fn reachable(path: &Path) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || tx.send(path.is_file()));
    rx.recv_timeout(REACH).unwrap_or(false)
}

/// 中身が変わったかの目印(本体と WAL の大きさ・更新時刻)
pub fn stamp(path: &Path) -> std::io::Result<J> {
    let one = |p: &Path| std::fs::metadata(p).and_then(|m| {
        let at = m.modified()?.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64);
        Ok([json!(m.len()), json!(at)])
    });
    let mut marks = one(path)?.to_vec();
    marks.extend(one(&pyos::with_suffix(path, "-wal")).into_iter().flatten());
    Ok(J::Array(marks))
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn tables(conn: &Connection) -> Result<Vec<String>, String> {
    let rows = select_text(conn, "SELECT name FROM sqlite_master WHERE type='table'", &[])?;
    Ok(rows.iter().map(|r| r.get("name").py_str()).collect())
}

pub fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    Ok(select_text(conn, &format!("PRAGMA table_info({})", quote(table)), &[])?.iter().map(|r| r.get("name").py_str()).collect())
}

/// 列の名前と、行ぜんぶ
pub fn whole(conn: &Connection, sql: &str) -> Result<(Vec<String>, Vec<Row>), String> {
    let names = conn.prepare(sql).map_err(|e| error_text(&e))?.column_names().iter().map(|n| n.to_string()).collect();
    Ok((names, select_text(conn, sql, &[])?))
}

pub fn to_j(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(f) => json!(f),
        Value::Text(t) => json!(t),
        Value::Blob(_) => json!(v.py_str()),
    }
}

pub fn to_value(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Int(*b as i64),
        J::Number(n) => n.as_i64().map_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0)), Value::Int),
        v => Value::Text(py_str(v)),
    }
}

pub fn to_cells(row: &Row) -> Cells {
    row.0.iter().map(|(k, v)| (k.clone(), to_j(v))).collect()
}

/// 書く仕事を1つにまとめる。断ったとき・途中で失敗したときは、元のまま
pub fn write<T>(path: &Path, work: impl FnOnce(&Connection) -> Result<T, Fault>) -> Source<T> {
    let conn = connect(path, false)?;
    let run = || -> Result<(), String> {
        for attempt in 0..3 {
            let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") else { return Ok(()) };
            let why = error_text(&e);
            if attempt == 2 || !why.to_lowercase().contains("locked") {
                return Err(why);
            }
            std::thread::sleep(Duration::from_secs(1 + attempt));
        }
        Ok(())
    };
    let failed = |why: String| SourceError { code: "write_failed", text: format!("共有の DB に書けません: {why}") };
    run().map_err(failed)?;
    let done = work(&conn).and_then(|v| Ok(conn.execute_batch("COMMIT").map(|_| v)?));
    done.map_err(|e| {
        let back = conn.execute_batch("ROLLBACK");
        match (e, back) {
            (Fault::Said(e), _) => e,
            (Fault::Sql(why), _) => failed(why),
        }
    })
}

/// 行を足す
pub fn put(conn: &Connection, table: &str, row: &Cells) -> Result<i64, Fault> {
    let names: Vec<String> = row.keys().map(|k| quote(k)).collect();
    let sql = format!("INSERT INTO {} ({}) VALUES ({})", quote(table), names.join(", "), vec!["?"; names.len()].join(", "));
    conn.execute(&sql, rusqlite::params_from_iter(row.values().map(to_value)))?;
    Ok(conn.last_insert_rowid())
}

/// 行を直す
pub fn change(conn: &Connection, table: &str, key: i64, row: &Cells) -> Result<(), Fault> {
    let sets: Vec<String> = row.keys().map(|k| format!("{} = ?", quote(k))).collect();
    let sql = format!("UPDATE {} SET {} WHERE rowid = ?", quote(table), sets.join(", "));
    conn.execute(&sql, rusqlite::params_from_iter(row.values().map(to_value).chain([Value::Int(key)])))?;
    Ok(())
}

/// 画面で見ていた中身のままか確かめてから、直す(`Some`)か消す(`None`)
pub fn touch(path: &Path, table: &str, key: i64, row: Option<Cells>, same: impl Fn(&Cells) -> bool) -> Source<()> {
    write(path, |conn| {
        let found = select_text(conn, &format!("SELECT * FROM {} WHERE rowid = ?", quote(table)), &[Value::Int(key)])?;
        let Some(now) = found.first() else {
            return if row.is_some() { said("no_row", "その行はもうありません(ほかの人が消しました)。読み直してください。") } else { Ok(()) };
        };
        if !same(&to_cells(now)) {
            let what = if row.is_some() { "直して" } else { "消して" };
            return said("stale_row", &format!("その行はほかの人が先に直しています。読み直してから{what}ください。"));
        }
        match &row {
            Some(row) => change(conn, table, key, row),
            None => {
                conn.execute(&format!("DELETE FROM {} WHERE rowid = ?", quote(table)), [key])?;
                Ok(())
            }
        }
    })
}

// --- タブ表示権限の表 ---

/// 表の行。表が無ければ `None`
pub fn read_rows(path: &Path) -> Source<Option<Vec<Cells>>> {
    let conn = connect(path, true)?;
    let read = || -> Result<Option<Vec<Cells>>, String> {
        if !tables(&conn)?.iter().any(|t| t == TABLE) {
            return Ok(None);
        }
        let have = table_columns(&conn, TABLE)?;
        let wanted: Vec<String> = COLUMNS.iter().filter(|(c, _)| have.iter().any(|h| h == c)).map(|(c, _)| quote(c)).collect();
        let sql = format!("SELECT rowid AS {}, {} FROM {} ORDER BY rowid", quote(ROW_KEY), wanted.join(", "), quote(TABLE));
        Ok(Some(select_text(&conn, &sql, &[])?.iter().map(to_cells).collect()))
    };
    read().or_else(|why| no("read_failed", format!("タブ表示権限を読めません: {why}")))
}

pub fn create_table(path: &Path) -> Source<()> {
    let conn = connect(path, false)?;
    let make = || -> Result<(), String> {
        if tables(&conn)?.iter().any(|t| t == TABLE) {
            return Ok(());
        }
        let cols: Vec<String> = COLUMNS.iter().map(|(n, k)| format!("{} {k}", quote(n))).collect();
        conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {} ({})", quote(TABLE), cols.join(", "))).map_err(|e| error_text(&e))?;
        log::info(NAME, &format!("タブ表示権限の表を作りました: {}", path.display()));
        Ok(())
    };
    make().or_else(|why| no("write_failed", format!("表を作れません: {why}")))
}

/// 画面が見ていた行(`was`)のままか
fn same(row: &Cells, was: &Cells) -> bool {
    let trimmed = |v: Option<&J>| strip(&v.map_or_else(String::new, text_or_empty)).to_string();
    was.iter().filter(|(k, _)| EDITABLE.contains(&k.as_str())).all(|(k, want)| match k.as_str() {
        "有効" => flag(row.get(k)) == if want.is_string() { flag(Some(want)) } else { truthy(want) },
        _ => trimmed(row.get(k)) == trimmed(Some(want)),
    })
}

pub fn insert(path: &Path, values: Cells) -> Source<()> {
    write(path, |conn| {
        if !tables(conn)?.iter().any(|t| t == TABLE) {
            return said("no_table", "タブ表示権限の表がありません。先に「表を作る」を押してください。");
        }
        put(conn, TABLE, &values).map(drop)
    })
}

pub fn update(path: &Path, key: i64, values: Cells, was: &Cells) -> Source<()> {
    touch(path, TABLE, key, Some(values), |row| same(row, was))
}

pub fn delete(path: &Path, key: i64, was: &Cells) -> Source<()> {
    touch(path, TABLE, key, None, |row| same(row, was))
}
