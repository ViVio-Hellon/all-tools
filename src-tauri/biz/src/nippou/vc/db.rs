//! VC計算マスタ(共有の sqlite3)を作る・前の版から直す・書く(元: `tools/nippou/nippou/vc/db.py`)
//!
//! - 無いと確かめたときだけ作る。別名で作ってから、**まだ無いときだけ**その名前にする
//! - WAL にしない。書くたびに、その日の最初だけ控えを取り、鍵が取れなければ少し待ってやり直す
//! - 行を直すのは、マスタ管理(`nippou/master.rs`)も同じ決まりでする

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::NaiveDateTime;
use rusqlite::{params_from_iter, Connection, ErrorCode, Row as Cells};
use serde_json::{json, Value as J};

use super::seed;
use crate::connection::{file_state, open_rw, put_if_absent, OpenError};
use crate::log;
use crate::pyjson::{dumps, py_repr};
use crate::pynum::Value;
use crate::pyos::{self, file_name};
use crate::source_db::quote_identifier as quote;
use crate::sqlite_toolkit::{error_text, is_lock_error};

const NAME: &str = "nippou.vc.db";
const SCHEMA: &str = include_str!("schema.sql");
const VERSION: &str = "3";
const BUSY: Duration = Duration::from_secs(2);
const LOCK_RETRY: u32 = 3;
const LOCK_WAIT: Duration = Duration::from_millis(500);
const BACKUP_KEEP: usize = 30;
const TABLES: [&str; 8] = ["VC品種", "VC内径選択肢", "枚数定尺", "早見表ブロック", "早見表値", "アプリ設定", "変更履歴", "_メタ"];

/// うまくいかなかったわけ
#[derive(Debug)]
pub enum Bad {
    /// ほかの端末が書いている
    Locked(String),
    /// 無い・届かない・開けない
    Unavailable(String),
    Sqlite(rusqlite::Error),
    /// 中身が読めない形(Python の例外と同じ文)
    Shape(String),
    /// 画面に出す断り。書かない
    Refused(String),
}

impl std::fmt::Display for Bad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locked(t) | Self::Unavailable(t) | Self::Shape(t) | Self::Refused(t) => f.write_str(t),
            Self::Sqlite(e) => f.write_str(&error_text(e)),
        }
    }
}

impl From<rusqlite::Error> for Bad {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

pub type Done<T> = Result<T, Bad>;

/// 仕事を頼んだ画面・端末のこと
pub struct Desk<'a> {
    pub path: &'a Path,
    pub now: NaiveDateTime,
    /// 変更履歴に残す (端末, ユーザー)
    pub who: (&'a str, &'a str),
}

impl Desk<'_> {
    pub fn stamp(&self) -> String {
        self.now.format("%Y/%m/%d %H:%M:%S").to_string()
    }
}

fn locked() -> Bad {
    Bad::Locked("ほかの端末がマスタを書き込み中です。少し待ってから、もう一度押してください。".into())
}

/// Python の `sqlite3.OperationalError` にあたるか
fn operational(e: &rusqlite::Error) -> bool {
    !matches!(e, rusqlite::Error::SqliteFailure(f, _) if matches!(f.code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt | ErrorCode::ConstraintViolation | ErrorCode::TypeMismatch | ErrorCode::TooBig))
}

fn lock_error(e: &rusqlite::Error) -> bool {
    is_lock_error(&error_text(e))
}

// ------------------------------------------------------------------ 値
pub fn cell(row: &Cells<'_>, at: usize) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(at)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(v) => Value::Float(v),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    })
}

/// 行ぜんぶ
pub fn rows(conn: &Connection, sql: &str, given: &[Value]) -> rusqlite::Result<Vec<Vec<Value>>> {
    let mut st = conn.prepare(sql)?;
    let width = st.column_count();
    let found = st.query_map(params_from_iter(given), |r| (0..width).map(|i| cell(r, i)).collect())?;
    found.collect()
}

pub fn row(conn: &Connection, sql: &str, given: &[Value]) -> rusqlite::Result<Option<Vec<Value>>> {
    Ok(rows(conn, sql, given)?.into_iter().next())
}

pub fn put(conn: &Connection, sql: &str, given: &[Value]) -> rusqlite::Result<usize> {
    conn.execute(sql, params_from_iter(given))
}

pub fn json_of(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(x) => json!(x),
        other => json!(other.py_str()),
    }
}

/// `float(値)`
pub fn float(v: &Value) -> Done<f64> {
    match v {
        Value::Int(i) => Ok(*i as f64),
        Value::Float(x) => Ok(*x),
        Value::Text(t) => crate::pynum::py_float(t).ok_or_else(|| Bad::Shape(format!("could not convert string to float: {}", py_repr(&json!(t))))),
        _ => Err(Bad::Shape("float() argument must be a string or a real number, not 'NoneType'".into())),
    }
}

/// `int(値)`
pub fn int(v: &Value) -> Done<i64> {
    match v {
        Value::Int(i) => Ok(*i),
        Value::Float(x) => Ok(*x as i64),
        Value::Text(t) => crate::pynum::py_int(t).ok_or_else(|| Bad::Shape(format!("invalid literal for int() with base 10: {}", py_repr(&json!(t))))),
        _ => Err(Bad::Shape("int() argument must be a string, a bytes-like object or a real number, not 'NoneType'".into())),
    }
}

/// `int(値 or 0)`
pub fn int_or_zero(v: &Value) -> Done<i64> {
    if v.truthy() { int(v) } else { Ok(0) }
}

// ------------------------------------------------------------------ 開く・書く
fn there(path: &Path) -> Done<bool> {
    file_state(path).map_err(|e| Bad::Unavailable(format!("VC計算マスタを確かめられません(作りません): {e}")))
}

fn require(path: &Path) -> Done<()> {
    if there(path)? { Ok(()) } else { Err(Bad::Unavailable(format!("マスタが見つかりません: {}", path.display()))) }
}

/// 読むだけで開いて、1つの時点の中身を読む
fn reading<T>(path: &Path, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Done<T> {
    require(path)?;
    let conn = open_rw(path, false, None, BUSY).map_err(|e| Bad::Unavailable(format!("マスタを開けません: {} ({e})", path.display())))?;
    let look = || {
        conn.execute_batch("PRAGMA query_only = ON; BEGIN")?;
        work(&conn)
    };
    let found = look();
    let _ = conn.execute_batch("ROLLBACK");
    found.map_err(|e| match e {
        e if operational(&e) && lock_error(&e) => Bad::Locked("ほかの端末がマスタを書き込み中で、読めませんでした。もう一度試してください。".into()),
        e if operational(&e) => Bad::Unavailable(format!("マスタを読めません: {}", error_text(&e))),
        e => Bad::Sqlite(e),
    })
}

/// 1つの取引で書く。`work` が断ったら何も変えない
pub fn writing<T>(desk: &Desk<'_>, work: impl FnOnce(&Connection) -> Done<T>) -> Done<T> {
    static ONE: Mutex<()> = Mutex::new(());
    require(desk.path)?;
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    backup_daily(desk);
    let conn = begin(desk.path)?;
    let done = work(&conn).and_then(|v| match conn.execute_batch("COMMIT") {
        Ok(()) => Ok(v),
        Err(e) if operational(&e) && lock_error(&e) => Err(locked()),
        Err(e) => Err(e.into()),
    });
    if done.is_err() {
        let _ = conn.execute_batch("ROLLBACK");
    }
    done
}

fn begin(path: &Path) -> Done<Connection> {
    let mut last = String::new();
    for attempt in 0..=LOCK_RETRY {
        let open = || -> Result<Connection, OpenError> {
            let conn = open_rw(path, false, None, BUSY)?;
            let mode: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
            if !mode.eq_ignore_ascii_case("delete") {
                log::warn(NAME, &format!("journal_mode を DELETE にできませんでした: {mode}"));
            }
            conn.execute_batch("PRAGMA foreign_keys = ON; BEGIN IMMEDIATE")?;
            Ok(conn)
        };
        match open() {
            Ok(conn) => return Ok(conn),
            Err(OpenError::Sqlite(e)) if operational(&e) && lock_error(&e) => {
                last = error_text(&e);
                if attempt < LOCK_RETRY {
                    let wait = LOCK_WAIT * (attempt + 1);
                    log::info(NAME, &format!("書き込みの鍵が取れません。{:.1}秒待ってやり直します({}回目)", wait.as_secs_f64(), attempt + 1));
                    std::thread::sleep(wait);
                }
            }
            Err(e) => return Err(Bad::Unavailable(format!("マスタへ書けません: {e}"))),
        }
    }
    log::warn(NAME, &format!("書き込みの鍵を取れませんでした: {last}"));
    Err(locked())
}

// ------------------------------------------------------------------ 更新番号・変更履歴
pub fn revision(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(row(conn, "SELECT 値 FROM \"_メタ\" WHERE キー = 'revision'", &[])?.and_then(|r| int(&r[0]).ok()).unwrap_or(0))
}

pub fn bump(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("INSERT INTO \"_メタ\" (キー, 値) VALUES ('revision', '1') ON CONFLICT(キー) DO UPDATE SET 値 = CAST(CAST(値 AS INTEGER) + 1 AS TEXT)")
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<usize> {
    put(conn, "INSERT INTO \"_メタ\" (キー, 値) VALUES (?, ?) ON CONFLICT(キー) DO UPDATE SET 値 = excluded.値", &[key.into(), value.into()])
}

/// 誰がいつ何を直したか
pub fn record(conn: &Connection, desk: &Desk<'_>, table: &str, operation: &str, line: Option<i64>, before: &J, after: &J) -> rusqlite::Result<()> {
    let text = |v: &J| if v.is_null() { Value::Null } else { dumps(v).into() };
    put(conn, "INSERT INTO \"変更履歴\" (日時, 端末, ユーザー, 表, 操作, 行, 変更前, 変更後) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[desk.stamp().into(), desk.who.0.into(), desk.who.1.into(), table.into(), operation.into(), line.map_or(Value::Null, Value::Int), text(before), text(after)])?;
    Ok(())
}

// ------------------------------------------------------------------ 控え
/// 直した日の最初に、元のファイルの控えを取る。取れなくても書くのは続ける
pub fn backup_daily(desk: &Desk<'_>) {
    static TAKEN: Mutex<Option<HashSet<(PathBuf, String)>>> = Mutex::new(None);
    let (path, day) = (desk.path, desk.now.format("%Y%m%d").to_string());
    let key = (path.to_path_buf(), day.clone());
    if TAKEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|t| t.contains(&key)) {
        return;
    }
    let part = |s: Option<&std::ffi::OsStr>| s.map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let (stem, ext) = (part(path.file_stem()), path.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy())));
    let folder = path.parent().unwrap_or(Path::new("")).join("backup");
    let target = folder.join(format!("{stem}_{day}{ext}"));
    let take = || -> Result<(), String> {
        pyos::make_dirs(&folder)?;
        if !target.exists() {
            let src = open_rw(path, false, None, BUSY).map_err(|e| e.to_string())?;
            let copy = || -> rusqlite::Result<()> {
                let mut dst = Connection::open(&target)?;
                let copied = rusqlite::backup::Backup::new(&src, &mut dst)?.run_to_completion(i32::MAX, Duration::from_millis(250), None);
                copied
            };
            copy().map_err(|e| error_text(&e))?;
            log::info(NAME, &format!("マスタの控えを取りました: {}", target.display()));
        }
        Ok(())
    };
    match take() {
        Ok(()) => {
            TAKEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(key);
            prune(&folder, &stem, &ext);
        }
        Err(why) => log::warn(NAME, &format!("マスタの控えを取れませんでした(書き込みは続けます): {why}")),
    }
}

fn prune(folder: &Path, stem: &str, ext: &str) {
    let day = |name: &str| name.strip_prefix(&format!("{stem}_")).and_then(|t| t.strip_suffix(ext)).is_some_and(|d| d.chars().count() == 8);
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| day(&file_name(p))).collect();
    files.sort();
    for old in files.iter().take(files.len().saturating_sub(BACKUP_KEEP)) {
        let _ = std::fs::remove_file(old);
    }
}

/// 決まりに合わずに断られたときの、画面に出す文
pub fn integrity_message(what: &str, why: &str, table: &str) -> String {
    if why.contains("UNIQUE") {
        let columns = why.split_once(':').map_or(why, |p| p.1);
        let names: Vec<&str> = columns.trim().split(',').map(|c| c.trim().rsplit('.').next().unwrap_or("")).collect();
        return format!("「{}」が同じ行がもうあります。", names.join("・"));
    }
    if why.contains("FOREIGN KEY") {
        if what != "削除" {
            return "親の表に無い品種名です(先に VC品種 / 早見表ブロック へ品種を足してください)。".into();
        }
        let children = match table {
            "VC品種" => "VC内径選択肢・早見表ブロック(計算品種)",
            "早見表ブロック" => "早見表値",
            _ => "VC内径選択肢・早見表値など",
        };
        return format!("この行はほかの表から使われているので消せません({children} に同じ品種名の行があります)。VC長さ計算 →「設定」→ 早見表の品種 なら、枠をマスごと・VC品種を使っている枠ごと、1回で消せます。");
    }
    if why.contains("NOT NULL") {
        return format!("「{}」は空にできません。", why.rsplit('.').next().unwrap_or(""));
    }
    if why.contains("CHECK") {
        return "値の範囲が違います(VC厚・内径・長さは 0 より大きい数、有効は 0 か 1)。".into();
    }
    format!("マスタへ書けませんでした: {why}")
}

// ------------------------------------------------------------------ 作る・前の版から直す
/// 表と初期値
pub fn fill(conn: &Connection, stamp: &str) -> rusqlite::Result<()> {
    let at = || Value::from(stamp);
    conn.execute_batch(SCHEMA)?;
    for (order, name, vendor, vcatu, inside) in seed::PRODUCTS {
        let note = seed::PRODUCT_NOTES.iter().find(|(n, _)| *n == name).map_or(Value::Null, |(_, t)| (*t).into());
        put(conn, "INSERT INTO \"VC品種\" (表示順, 品種名, 業者名, VC厚, 内径, 有効, 備考, 更新日時) VALUES (?, ?, ?, ?, ?, 1, ?, ?)",
            &[order.into(), name.into(), vendor.into(), vcatu.into(), inside.map_or(Value::Null, Value::Float), note, at()])?;
    }
    for (name, order, label, inside) in seed::INNER_CHOICES {
        put(conn, "INSERT INTO \"VC内径選択肢\" (品種名, 表示順, 表示名, 内径, 更新日時) VALUES (?, ?, ?, ?, ?)", &[name.into(), order.into(), label.into(), inside.into(), at()])?;
    }
    for (order, key, label, length) in seed::SHEETS {
        put(conn, "INSERT INTO \"枚数定尺\" (表示順, 記号, 表示名, 長さmm, 有効, 更新日時) VALUES (?, ?, ?, ?, 1, ?)", &[order.into(), key.into(), label.into(), length.into(), at()])?;
    }
    for (order, name, vendor, tone, product) in seed::QUICK_BLOCKS {
        put(conn, "INSERT INTO \"早見表ブロック\" (表示順, 品種名, 業者名, 枠色, 有効, 更新日時, 計算品種) VALUES (?, ?, ?, ?, 1, ?, ?)",
            &[order.into(), name.into(), vendor.into(), tone.into(), at(), product.map_or(Value::Null, Value::from)])?;
    }
    for (name, inside, cells) in seed::QUICK_VALUES {
        let typed = seed::QUICK_BLOCKS.iter().any(|b| b.1 == name && b.4.is_none());
        for &(thickness, length) in cells {
            put(conn, "INSERT INTO \"早見表値\" (品種名, 内径, 肉厚, 長さ, 更新日時) VALUES (?, ?, ?, ?, ?)",
                &[name.into(), inside.into(), thickness.into(), if typed { length.into() } else { Value::Null }, at()])?;
        }
    }
    settings(conn, stamp)?;
    meta_set(conn, "schema_version", VERSION)?;
    meta_set(conn, "revision", "1")?;
    meta_set(conn, "created_at", stamp)?;
    Ok(())
}

/// 足りない設定だけを足す
fn settings(conn: &Connection, stamp: &str) -> rusqlite::Result<()> {
    for (key, value, note) in seed::SETTINGS {
        put(conn, "INSERT OR IGNORE INTO \"アプリ設定\" (キー, 値, 説明, 更新日時) VALUES (?, ?, ?, ?)", &[key.into(), value.into(), note.into(), stamp.into()])?;
    }
    Ok(())
}

/// 無ければ作り、前の版なら直す。`ok` `created` `exists` `upgraded`
pub fn ensure(desk: &Desk<'_>) -> Done<&'static str> {
    let path = desk.path;
    if there(path)? {
        return upgrade(desk);
    }
    let folder = path.parent().unwrap_or(Path::new(""));
    if !folder.is_dir() {
        return Err(Bad::Unavailable(format!("VC計算マスタの置き場所(フォルダ)がありません: {}", folder.display())));
    }
    let tmp = path.with_file_name(format!(".{}.{}.creating", file_name(path), pyos::unique()));
    let make = || -> rusqlite::Result<()> {
        let mut conn = Connection::open(&tmp)?;
        conn.pragma_update_and_check(None, "journal_mode", "DELETE", |_| Ok(()))?;
        let tx = conn.transaction()?;
        fill(&tx, &desk.stamp())?;
        tx.commit()
    };
    let made = make().map_err(Bad::from).and_then(|()| match put_if_absent(&tmp, path) {
        Ok(()) => Ok("created"),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok("exists"),
        Err(e) => Err(Bad::Unavailable(pyos::error_text(&e, path))),
    });
    let _ = std::fs::remove_file(&tmp);
    match made {
        Ok("created") => log::info(NAME, &format!("マスタを初期値で作りました: {}", path.display())),
        Ok(_) => log::info(NAME, &format!("ほかの端末が先にマスタを作りました: {}", path.display())),
        _ => {}
    }
    made
}

fn upgrade(desk: &Desk<'_>) -> Done<&'static str> {
    let path = desk.path;
    let (have, keys, version) = reading(path, |conn| {
        let first = |sql: &str| -> rusqlite::Result<HashSet<String>> { Ok(rows(conn, sql, &[])?.iter().map(|r| r[0].py_str()).collect()) };
        let have = first("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let keys = if have.contains("アプリ設定") { first("SELECT キー FROM \"アプリ設定\"")? } else { HashSet::new() };
        let version = if have.contains("_メタ") { row(conn, "SELECT 値 FROM \"_メタ\" WHERE キー = 'schema_version'", &[])?.map(|r| r[0].py_str()) } else { None };
        Ok((have, keys, version))
    })?;
    let missing: Vec<&str> = TABLES.into_iter().filter(|t| !have.contains(*t)).collect();
    let mut lacking: Vec<&str> = seed::SETTINGS.iter().map(|s| s.0).filter(|k| !keys.contains(*k)).collect();
    lacking.sort_unstable();
    if missing.is_empty() && lacking.is_empty() && !version.as_deref().is_some_and(|v| v < VERSION) {
        return Ok("ok");
    }
    if have.is_empty() {
        return Err(Bad::Unavailable(format!("マスタのファイルに表が1つもありません: {}", path.display())));
    }
    writing(desk, |conn| {
        let version = version.as_deref().unwrap_or("");
        if version == "1" {
            from_1(conn, desk)?;
        }
        if ["1", "2"].contains(&version) {
            from_2(conn, desk)?;
        }
        conn.execute_batch(SCHEMA)?;
        settings(conn, &desk.stamp())?;
        meta_set(conn, "schema_version", VERSION)?;
        bump(conn)?;
        Ok(())
    })?;
    log::info(NAME, &format!("マスタに足りない表・設定を足しました: {} {}", py_repr(&json!(missing)), py_repr(&json!(lacking))));
    Ok("upgraded")
}

/// 版2 → 3: 枚数定尺の表示名を 1×2 / 2×4 / 5×10 に
fn from_2(conn: &Connection, desk: &Desk<'_>) -> rusqlite::Result<()> {
    for (_, key, label, _) in seed::SHEETS {
        let Some(found) = row(conn, "SELECT rowid, 表示名 FROM \"枚数定尺\" WHERE 記号 = ?", &[key.into()])? else { continue };
        if !matches!(&found[1], Value::Null) && !["", key].contains(&found[1].py_str().as_str()) {
            continue;
        }
        put(conn, "UPDATE \"枚数定尺\" SET 表示名 = ?, 更新日時 = ? WHERE rowid = ?", &[label.into(), desk.stamp().into(), found[0].clone()])?;
        let line = if let Value::Int(i) = found[0] { Some(i) } else { None };
        record(conn, desk, "枚数定尺", "更新", line, &json!({"表示名": json_of(&found[1])}), &json!({"表示名": label}))?;
    }
    record(conn, desk, "_メタ", "スキーマ更新", None, &json!({"schema_version": "2"}), &json!({"schema_version": "3", "内容": "枚数定尺の表示名を 1×2 / 2×4 / 5×10 にする"}))?;
    log::info(NAME, "マスタを版3に更新しました(枚数定尺の表示名)");
    Ok(())
}

/// 版1 → 2: 早見表を式から出す・肉厚の逆算を使う
fn from_1(conn: &Connection, desk: &Desk<'_>) -> rusqlite::Result<()> {
    let columns = rows(conn, "PRAGMA table_info(\"早見表ブロック\")", &[])?;
    if !columns.iter().any(|c| c[1].py_str() == "計算品種") {
        conn.execute_batch("ALTER TABLE \"早見表ブロック\" ADD COLUMN \"計算品種\" TEXT REFERENCES \"VC品種\"(\"品種名\") ON UPDATE CASCADE ON DELETE RESTRICT")?;
    }
    let products: HashSet<String> = rows(conn, "SELECT 品種名 FROM \"VC品種\"", &[])?.iter().map(|r| r[0].py_str()).collect();
    for (_, name, _, _, product) in seed::QUICK_BLOCKS {
        if let Some(product) = product.filter(|p| products.contains(*p)) {
            put(conn, "UPDATE \"早見表ブロック\" SET 計算品種 = ? WHERE 品種名 = ? AND 計算品種 IS NULL", &[product.into(), name.into()])?;
        }
    }
    conn.execute_batch("ALTER TABLE \"早見表値\" RENAME TO \"早見表値_v1\"")?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch("INSERT INTO \"早見表値\" (品種名, 内径, 肉厚, 長さ, 更新日時) SELECT v.品種名, v.内径, v.肉厚, CASE WHEN b.計算品種 IS NULL THEN v.長さ END, v.更新日時 \
                        FROM \"早見表値_v1\" v JOIN \"早見表ブロック\" b ON b.品種名 = v.品種名; DROP TABLE \"早見表値_v1\"")?;
    let note = seed::SETTINGS.iter().find(|s| s.0 == "肉厚の逆算").map_or("", |s| s.2);
    put(conn, "UPDATE \"アプリ設定\" SET 値 = '1', 説明 = ?, 更新日時 = ? WHERE キー = '肉厚の逆算' AND 値 = '0'", &[note.into(), desk.stamp().into()])?;
    record(conn, desk, "_メタ", "スキーマ更新", None, &json!({"schema_version": "1"}), &json!({"schema_version": "2", "内容": "早見表をブックの式から出す・肉厚の逆算を使う"}))?;
    log::info(NAME, "マスタを版2に更新しました(早見表を式から出す・肉厚の逆算を使う)");
    Ok(())
}

/// 表・列の名前
pub fn q(name: &str) -> String {
    quote(name)
}
