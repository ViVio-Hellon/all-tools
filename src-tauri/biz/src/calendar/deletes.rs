//! 共有から消す予約(元: `calendar_app/sync/deletes.py`)

use std::collections::HashMap;

use rusqlite::Connection;
use serde_json::{Map, Value as J};

use super::importer::date_key;
use super::outbox::{sending_op_id, was_sent, OP_ID, REST};
use super::store::{count, mark_deletes_sent, pending_deletes, queue_pending_delete, sanitize, Sql, DATA};
use crate::calendar_source_db::{build_delete_one, quote_identifier, Source, SourceConnection};
use crate::pyjson::py_str;
use crate::pynum::Value;
use crate::sqlite_toolkit::Row;

/// 同じ行かを確かめる欄
const SAME: [&str; 6] = ["日付", "区分", "登録内容", "識別コード", "班", "ライン"];

fn to_json(v: &Value) -> J {
    match v {
        Value::Bool(b) => (*b).into(),
        Value::Int(n) => (*n).into(),
        Value::Float(f) => (*f).into(),
        other => other.py_str().into(),
    }
}
fn from_json(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0)), Value::Int),
        other => Value::Text(py_str(other)),
    }
}

/// 消した行が共有に届いている(かもしれない)なら、共有からも消す予約を残す
pub fn queue_delete(conn: &Connection, row: &Row, id: i64) -> Sql<bool> {
    let access = row.get("access_id");
    let op = if *access == Value::Null { sending_op_id(conn, &REST, id)? } else { None };
    if *access == Value::Null && op.is_none() && !was_sent(conn, &REST, id)? {
        return Ok(false);
    }
    let text = |name: &str| if row.get(name).truthy() { to_json(row.get(name)) } else { "".into() };
    let mut key: Map<String, J> = SAME.iter().map(|n| (n.to_string(), text(n))).collect();
    if let Some(op) = op.filter(|t| !t.is_empty()) {
        key.insert(OP_ID.into(), op.into());
    }
    queue_pending_delete(conn, DATA, access, key).map(|()| true)
}

fn key_of(row: &Row) -> Result<Map<String, J>, serde_json::Error> {
    let text = row.get("natural_key").text_or_empty();
    serde_json::from_str(if text.is_empty() { "{}" } else { &text })
}

/// `wanted` と同じ登録を消す予約が、まだ送れずに残っているか
pub fn waiting(conn: &Connection, table: &str, wanted: &HashMap<&str, String>) -> Sql<bool> {
    let same = |key: Map<String, J>| wanted.iter().all(|(n, v)| key.get(*n).filter(|x| from_json(x).truthy()).map_or_else(String::new, py_str) == *v);
    Ok(pending_deletes(conn)?.iter().any(|r| r.get("table_name").py_str() == table && key_of(r).is_ok_and(same)))
}

pub fn pending_count(conn: &Connection) -> Sql<i64> {
    count(conn, "SELECT COUNT(*) AS cnt FROM \"_pending_deletes\" WHERE \"sent_at\" IS NULL", &[])
}

/// 予約を共有へ伝える。返すのは済ませた数。伝えられない理由は `errors` へ
pub fn forward(conn: &Connection, source: &SourceConnection, table: &str, errors: &mut Vec<String>) -> Sql<usize> {
    let mut sent = Vec::new();
    for row in pending_deletes(conn)?.iter().filter(|r| r.get("table_name").py_str() == table) {
        let seq = if let Value::Int(n) = row.get("seq") { *n } else { 0 };
        let key = key_of(row).map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e)))?;
        match forward_one(source, table, row.get("access_id"), &key) {
            Ok(()) => sent.push(seq),
            Err(e) => errors.push(format!("{table}(seq={seq}): {e}")),
        }
    }
    if !sent.is_empty() {
        mark_deletes_sent(conn, &sent)?;
    }
    Ok(sent.len())
}

fn forward_one(source: &SourceConnection, table: &str, access: &Value, key: &Map<String, J>) -> Source<()> {
    let target: Vec<(&str, Value)> = if access.truthy() {
        // 同じ番号が、別の登録に使われていれば消さない
        match same_row(source, table, access, key)? {
            None => return Ok(()),
            Some(w) => w,
        }
    } else {
        let op = key.get(OP_ID).map(from_json).filter(Value::truthy);
        match op {
            Some(op) if source.columns(table)?.iter().any(|c| c == OP_ID) => vec![(OP_ID, op)],
            _ => key.iter().filter(|(k, v)| !v.is_null() && v.as_str() != Some("") && k.as_str() != OP_ID)
                .map(|(k, v)| (k.as_str(), from_json(v))).collect(),
        }
    };
    if target.is_empty() {
        return Ok(());
    }
    let (sql, params) = build_delete_one(table, &target)?;
    source.execute(&sql, &params).map(|_| ())
}

fn same_row(source: &SourceConnection, table: &str, id: &Value, key: &Map<String, J>) -> Source<Option<Vec<(&'static str, Value)>>> {
    let rows = source.query(&format!("SELECT * FROM {} WHERE \"ID\" = ?", quote_identifier(table)?), std::slice::from_ref(id))?;
    let Some(now) = rows.first() else {
        return Ok(None);
    };
    let there = |name: &str| now.0.iter().any(|(k, _)| k == name);
    for name in SAME.iter().filter(|n| there(n)) {
        let Some(wanted) = key.get(*name).map(from_json) else { continue };
        let read = |v: &Value| if *name == "日付" { date_key(v) } else { sanitize(v) };
        if read(now.get(name)) != read(&wanted) {
            return Ok(None);
        }
    }
    let mut target = vec![("ID", id.clone())];
    target.extend(SAME.iter().filter(|n| *now.get(n) != Value::Null).map(|n| (*n, now.get(n).clone())));
    Ok(Some(target))
}
