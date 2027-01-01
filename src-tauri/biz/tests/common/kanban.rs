//! 看板の DB を、見本と同じ形にして見る
use std::path::Path;

use rusqlite::types::Value as Sql;
use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::{f, hex, s};

pub const TABLES: [&str; 9] = ["meta", "line_source", "kanban_item", "line_status", "operation_log", "app_lock", "kanban_event", "kanban_comment", "comment_read"];

fn show(v: Sql) -> J {
    match v {
        Sql::Null => J::Null,
        Sql::Integer(i) => json!(i),
        Sql::Real(x) => json!(x),
        Sql::Text(t) => json!(t),
        Sql::Blob(b) => json!(hex(&b)),
    }
}

pub fn rows_of(c: &Connection, sql: &str) -> rusqlite::Result<(Vec<String>, Vec<Vec<Sql>>)> {
    let mut st = c.prepare(sql)?;
    let names: Vec<String> = st.column_names().into_iter().map(String::from).collect();
    let n = names.len();
    let rows = st.query_map([], |r| (0..n).map(|i| r.get(i)).collect())?.collect::<Result<_, _>>()?;
    Ok((names, rows))
}

/// 手元DB の表ぜんぶ(見本の `dump_db` と同じ形)
pub fn local(path: &Path) -> J {
    let c = Connection::open(path).unwrap();
    TABLES.iter().map(|t| {
        let (names, rows) = rows_of(&c, &format!("SELECT * FROM {t} ORDER BY rowid")).unwrap();
        let mut out = vec![json!(names)];
        out.extend(rows.into_iter().map(|r| r.into_iter().map(|v| if let Sql::Real(x) = v { f(x) } else { show(v) }).collect::<J>()));
        J::Array(out)
    }).collect()
}

/// 共有のファイル1つ(表の形と中身)
pub fn shared(path: &Path) -> J {
    if std::fs::metadata(path).map_or(true, |m| m.len() == 0) {
        return J::Null;
    }
    let c = Connection::open(path).unwrap();
    let (_, tables) = rows_of(&c, "SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
    tables.into_iter().map(|t| {
        let name = show(t[0].clone());
        let mut out = vec![name.clone(), show(t[1].clone())];
        out.extend(rows_of(&c, &format!("SELECT rowid, * FROM [{}] ORDER BY rowid", s(&name))).unwrap().1.into_iter().map(|r| r.into_iter().map(show).collect::<J>()));
        J::Array(out)
    }).collect()
}
