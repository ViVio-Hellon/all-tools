//! カレンダーの手元DB(元: `calendar_app/db.py` と `repository.py` の書く側)。
//!
//! 手元DB は「共有の写し」と「まだ送れていない入力」の置き場所。表の形は Python と1字も変えない
//! (`store.sql` は Python の `db._SCHEMA` の写し。見本の試験が、違いを見つける)

use std::path::Path;
use std::time::Duration;

use chrono::{Local, NaiveDate};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::deletes::queue_delete;
use super::records::{rows, DayRecord, Worker, DATE_KEY};
use crate::pyjson::dumps;
use crate::pynum::{strip, Value};
use crate::sqlite_toolkit::{error_text, insert_record, run, sanitize_for_db, Retry, Row};

pub const DATA: &str = "休み管理";
pub const HISTORY: &str = "削除履歴";
pub const MEMBERS: &str = "班員名簿";
pub const WRITER: &str = "記入班";
pub const STAMP: &str = "登録日時";
/// 後から足した列(無い手元DB・無い共有の表には足す)
pub const ADDED: [&str; 2] = [WRITER, STAMP];
pub const DATETIME: &str = "%Y/%m/%d %H:%M:%S";
const SCHEMA: &str = include_str!("store.sql");
const SYNC_TABLE: &str = include_str!("store_sync.sql");
const VIEW_COLUMNS: [&str; 12] = ["ID", "日付", "区分", "登録内容", "識別コード", "直", "残業者", "早出者", "班", "ライン", WRITER, STAMP];

pub type Sql<T> = rusqlite::Result<T>;

/// 開いて、表の形をそろえる。壊れていれば断る(よけるのは起動のとき)
pub fn connect(path: &Path) -> Sql<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    upgrade(&conn)?;
    ensure_sync_table(&conn)?;
    Ok(conn)
}

fn columns(conn: &Connection, table: &str) -> Sql<Vec<String>> {
    conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?.query_map([], |r| r.get(1))?.collect()
}

fn upgrade(conn: &Connection) -> Sql<()> {
    let present = columns(conn, DATA)?;
    for name in ADDED.iter().filter(|n| !present.iter().any(|p| p == *n)) {
        match conn.execute_batch(&format!("ALTER TABLE \"{DATA}\" ADD COLUMN \"{name}\" TEXT NOT NULL DEFAULT ''")) {
            // ほかの口が先に足した
            Err(e) if error_text(&e).to_lowercase().contains("duplicate column") => {}
            other => other?,
        }
    }
    let view = format!("{DATA}_送信用");
    if columns(conn, &view)? != VIEW_COLUMNS {
        let names: Vec<String> = VIEW_COLUMNS.iter().map(|n| format!("\"{n}\"")).collect();
        conn.execute_batch(&format!("DROP VIEW IF EXISTS \"{view}\"; CREATE VIEW IF NOT EXISTS \"{view}\" AS\nSELECT {}\nFROM \"{DATA}\";", names.join(",")))?;
    }
    Ok(())
}

/// 送ったかどうかの記録の表
pub fn ensure_sync_table(conn: &Connection) -> Sql<()> {
    conn.execute_batch(SYNC_TABLE)?;
    let present = columns(conn, "Access同期記録")?;
    for (name, kind) in [("状態", "TEXT NOT NULL DEFAULT '済'"), ("送信ID", "TEXT")] {
        if !present.iter().any(|p| p == name) {
            conn.execute_batch(&format!("ALTER TABLE [Access同期記録] ADD COLUMN {name} {kind}"))?;
        }
    }
    Ok(())
}

pub fn now_string() -> String {
    Local::now().format(DATETIME).to_string()
}

/// `None` は空、ほかは文字にして、タブ・改行を空白にし、前後を落とす
pub fn sanitize(value: &Value) -> String {
    if *value == Value::Null { String::new() } else { sanitize_for_db(&value.py_str()) }
}

pub fn exec(conn: &Connection, sql: &str, params: &[Value]) -> Sql<i64> {
    run(conn, sql, params)
}

pub fn get_meta(conn: &Connection, key: &str) -> Sql<String> {
    Ok(rows(conn, "SELECT \"value\" FROM \"_sync_meta\" WHERE \"key\"=?", &[key])?.first().map_or_else(String::new, |r| r.get("value").text_or_empty()))
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Sql<()> {
    exec(conn, "INSERT INTO \"_sync_meta\" (\"key\",\"value\") VALUES (?,?) ON CONFLICT(\"key\") DO UPDATE SET \"value\"=excluded.\"value\"",
         &[key.into(), value.into()]).map(|_| ())
}

/// まとめて確定する。途中で失敗したら、無かったことにする(Python の `with conn`)
pub fn whole<T, E: From<rusqlite::Error>>(conn: &Connection, work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    if conn.is_autocommit() {
        conn.execute_batch("BEGIN")?;
    }
    match work() {
        Ok(v) => {
            conn.execute_batch("COMMIT")?;
            Ok(v)
        }
        Err(e) => {
            rollback(conn);
            Err(e)
        }
    }
}

pub fn rollback(conn: &Connection) {
    if !conn.is_autocommit() {
        let _ = conn.execute_batch("ROLLBACK");
    }
}

/// 書き込みの錠を取る。待つのは `busy_timeout` まで
pub fn begin_immediate(conn: &Connection) -> Sql<()> {
    if !conn.is_autocommit() {
        conn.execute_batch("COMMIT")?;
    }
    conn.execute_batch("BEGIN IMMEDIATE")
}

/// 登録する1件。空の欄は空のまま
#[derive(Default, Clone)]
pub struct New<'a> {
    pub kubun: &'a str,
    pub naiyou: &'a str,
    pub code: &'a str,
    pub shift: &'a str,
    pub overtime: &'a str,
    pub early: &'a str,
    pub group: &'a str,
    pub line: &'a str,
    pub writer: &'a str,
}

/// 1件を足す。時刻は、送った時刻ではなく、登録を押した時刻
pub fn save_record(conn: &Connection, day: NaiveDate, new: &New) -> Result<i64, String> {
    let (date, now) = (day.format(DATE_KEY).to_string(), now_string());
    let clean = |t: &str| Value::Text(sanitize_for_db(t));
    let values = [
        ("日付", Value::Text(date)), ("区分", clean(new.kubun)), ("登録内容", clean(new.naiyou)), ("識別コード", clean(new.code)),
        ("直", clean(new.shift)), ("残業者", clean(new.overtime)), ("早出者", clean(new.early)), ("班", clean(new.group)),
        ("ライン", clean(new.line)), (WRITER, clean(new.writer)), (STAMP, clean(&now)),
    ];
    let done = insert_record(conn, DATA, &values, Retry::default());
    match done.lastrowid {
        Some(id) if done.ok => Ok(id),
        _ => Err(done.error.unwrap_or_else(|| "save_record に失敗しました".into())),
    }
}

/// 選んだものを消し、削除履歴に残す。確定までを1つにまとめる。返すのは消した数
pub fn delete_records(conn: &Connection, ids: &[i64], operator: &str) -> Sql<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let stamp = now_string();
    whole(conn, || {
        let mut deleted = 0;
        for id in ids {
            let Some(row) = one(conn, &format!("SELECT * FROM \"{DATA}\" WHERE \"ID\"=?"), &[Value::Int(*id)])? else {
                continue;
            };
            let raw = |name: &str| Value::Text(row.get(name).text_or_empty());
            exec(conn, &format!("INSERT INTO \"{HISTORY}\" (\"削除日時\", \"削除実行者\", \"対象日付\", \"区分\", \"登録内容\", \"識別コード\", \"班\", \"ライン\") \
                                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
                 &[stamp.as_str().into(), operator.into(), row.get("日付").clone(), raw("区分"), raw("登録内容"), raw("識別コード"), raw("班"), raw("ライン")])?;
            queue_delete(conn, &row, *id)?;
            exec(conn, &format!("DELETE FROM \"{DATA}\" WHERE \"ID\"=?"), &[Value::Int(*id)])?;
            deleted += 1;
        }
        Ok(deleted)
    })
}

/// 引く(値は何でもよい)
pub fn find(conn: &Connection, sql: &str, params: &[Value]) -> Sql<Vec<Row>> {
    crate::sqlite_toolkit::select(conn, sql, params, &|b| std::str::from_utf8(b).ok().map(String::from))
}

pub fn one(conn: &Connection, sql: &str, params: &[Value]) -> Sql<Option<Row>> {
    Ok(find(conn, sql, params)?.into_iter().next())
}

pub fn count(conn: &Connection, sql: &str, params: &[Value]) -> Sql<i64> {
    conn.query_row(sql, rusqlite::params_from_iter(params), |r| r.get(0))
}

pub fn day_records(conn: &Connection, day: NaiveDate) -> Sql<Vec<DayRecord>> {
    let key = day.format(DATE_KEY).to_string();
    Ok(rows(conn, &format!("SELECT * FROM \"{DATA}\" WHERE \"日付\"=? ORDER BY \"ID\""), &[&key])?.iter().map(DayRecord::read).collect())
}

/// 同じ日に同じ人が登録済みか
pub fn exists_record(conn: &Connection, day: NaiveDate, code: &str) -> Sql<bool> {
    let key = day.format(DATE_KEY).to_string();
    Ok(count(conn, &format!("SELECT COUNT(*) AS cnt FROM \"{DATA}\" WHERE \"日付\"=? AND \"識別コード\"=?"), &[key.into(), code.into()])? > 0)
}

pub fn member_count(conn: &Connection) -> Sql<i64> {
    count(conn, &format!("SELECT COUNT(*) AS cnt FROM \"{MEMBERS}\""), &[])
}

/// この端末のラインで選べる作業者。ライン → 読み → 名前の順
pub fn workers(conn: &Connection, my_line: &str) -> Sql<Vec<Worker>> {
    let mut found = Vec::new();
    for row in rows(conn, &format!("SELECT * FROM \"{MEMBERS}\""), &[])? {
        let text = |name: &str| strip(&row.get(name).text_or_empty()).to_string();
        let line = text("担当ライン");
        // LVC と L-1 は同じ人が兼ねる
        let target = match my_line {
            "作業長" => !line.is_empty(),
            "LVC" | "L-1" => line == "LVC" || line == "L-1",
            mine => line == mine,
        };
        if target {
            found.push(Worker { code: text("管理番号"), group: text("班"), name: text("名前"), reading: text("読み"), line });
        }
    }
    found.sort_by(|a, b| (&a.line, &a.reading, &a.name).cmp(&(&b.line, &b.reading, &b.name)));
    Ok(found)
}

/// 名簿に居る「ライン・班」の組み合わせ
pub fn line_groups(conn: &Connection) -> Sql<Vec<(String, String)>> {
    let sql = format!("SELECT DISTINCT \"担当ライン\", \"班\" FROM \"{MEMBERS}\" WHERE \"担当ライン\" <> '' AND \"班\" <> '' ORDER BY \"担当ライン\", \"班\"");
    let text = |v: &Value| strip(&v.py_str()).to_string();
    Ok(rows(conn, &sql, &[])?.iter().map(|r| (text(r.get("担当ライン")), text(r.get("班")))).collect())
}

/// 共有から消す予約を残す
pub fn queue_pending_delete(conn: &Connection, table: &str, source_id: &Value, natural_key: Map<String, J>) -> Sql<()> {
    exec(conn, "INSERT INTO \"_pending_deletes\" (\"table_name\",\"access_id\",\"natural_key\",\"created_at\") VALUES (?,?,?,?)",
         &[table.into(), source_id.clone(), dumps(&json!(natural_key)).into(), now_string().into()]).map(|_| ())
}

pub fn pending_deletes(conn: &Connection) -> Sql<Vec<Row>> {
    find(conn, "SELECT * FROM \"_pending_deletes\" WHERE \"sent_at\" IS NULL ORDER BY \"seq\"", &[])
}

pub fn mark_deletes_sent(conn: &Connection, seqs: &[i64]) -> Sql<()> {
    let stamp = now_string();
    whole(conn, || {
        for seq in seqs {
            exec(conn, "UPDATE \"_pending_deletes\" SET \"sent_at\"=? WHERE \"seq\"=?", &[stamp.as_str().into(), Value::Int(*seq)])?;
        }
        Ok(())
    })
}
