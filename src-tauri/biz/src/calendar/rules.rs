//! 休み・連絡を共有へ送る(元: `calendar_app/sync/business_rules.py`)。
//! 同じ人・同じ日の休みを、別の端末が先に登録していれば送らない(確かめると入れるを1つにまとめる)

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use rusqlite::Connection;

use super::deletes::waiting;
use super::outbox::{already_sent, claim, ensure_op_id, id_of, mark_synced, release, values_of, OP_ID, REST as SPEC};
use super::records::REST;
use super::store::{Sql, ADDED, DATA};
use crate::calendar_source_db::{is_transient_error, quote_identifier, Source, SourceConnection};
use crate::pynum::{strip, Value};
use crate::sqlite_toolkit::Row;

#[derive(Default)]
pub struct Sent {
    pub sent: usize,
    pub duplicates: usize,
    pub errors: Vec<String>,
    /// 先に登録があったので送らなかったもの
    pub skipped: Vec<Row>,
}

/// 二重の登録を確かめる文。確かめない行なら None。自分が前に送った行(`own` = この行の送信ID)は数えない
fn guard(row: &Row, own: Option<Value>) -> Option<(String, Vec<Value>)> {
    if *row.get("区分") != Value::from(REST) {
        return None;
    }
    let code = strip(&row.get("識別コード").text_or_empty()).to_string();
    if code.is_empty() || code == "-" || !matches!(row.get("日付"), Value::Text(t) if !t.is_empty()) {
        return None;
    }
    let mut sql = format!("SELECT COUNT(*) AS cnt FROM \"{DATA}\" WHERE \"日付\" = ? AND \"識別コード\" = ? AND \"区分\" = ?");
    let mut params = vec![row.get("日付").clone(), code.into(), REST.into()];
    if let Some(own) = own {
        sql += &format!(" AND \"{OP_ID}\" IS NOT ?");
        params.push(own);
    }
    Some((sql, params))
}

type Known = HashMap<(String, String), HashSet<&'static str>>;
static REFUSED: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);

/// 後から足した列を共有にも足す。足せなかった列(送るときに抜く)を返す
fn missing_columns(source: &SourceConnection, table: &str) -> Source<HashSet<&'static str>> {
    let present = source.columns(table)?;
    let missing: HashSet<&str> = ADDED.into_iter().filter(|n| !present.iter().any(|p| p == n)).collect();
    if present.is_empty() {
        return Ok(HashSet::new());
    }
    let key = (source.path.display().to_string(), table.to_string());
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if missing.is_empty() {
        refused.remove(&key);
        return Ok(missing);
    }
    if let Some(known) = refused.get(&key) {
        return Ok(known & &missing);
    }
    let mut failed = HashSet::new();
    for name in ADDED.into_iter().filter(|n| missing.contains(n)) {
        let sql = format!("ALTER TABLE {} ADD COLUMN {} TEXT NOT NULL DEFAULT ''", quote_identifier(table)?, quote_identifier(name)?);
        if let Err(e) = source.execute(&sql, &[]) {
            let text = e.to_string();
            if !text.to_lowercase().contains("duplicate column") && !is_transient_error(&text) {
                failed.insert(name);
            }
        }
    }
    if !failed.is_empty() {
        refused.insert(key, failed.clone());
    }
    Ok(failed)
}

pub fn send(conn: &Connection, source: &SourceConnection) -> Sql<Sent> {
    let mut out = Sent::default();
    let mut claim = claim(conn, &SPEC)?;
    if claim.rows.is_empty() {
        return Ok(out);
    }
    let (ready, unsendable) = match ensure_op_id(source, &SPEC).and_then(|r| Ok((r, missing_columns(source, DATA)?))) {
        Ok(v) => v,
        Err(e) => {
            release(conn, &SPEC, &claim.all(), &claim)?;
            out.errors.push(format!("{DATA}: {e}"));
            return Ok(out);
        }
    };
    let (mut failed, mut tried) = (Vec::new(), Vec::new());
    let mut each = || -> Sql<()> {
        for row in &claim.rows {
            let id = id_of(row);
            let guard = guard(row, ready.then(|| claim.op_id(id)));
            if guard.is_some() {
                // 同じ登録を消す予約がまだ伝わっていない。先に入れると「登録済み」と断られるので、次の回に送る
                let wanted = ["日付", "区分", "識別コード"].map(|n| (n, row.get(n).text_or_empty())).into();
                if waiting(conn, DATA, &wanted)? {
                    failed.push(id);
                    continue;
                }
            }
            let mut values = values_of(row);
            values.retain(|(n, _)| !unsendable.contains(n));
            if ready {
                values.push((OP_ID, claim.op_id(id)));
            }
            let sent = match &guard {
                None => source.insert(DATA, &values).map(|_| true),
                Some((sql, params)) => source.insert_unless(DATA, &values, sql, params),
            };
            match sent {
                Ok(true) => {}
                Ok(false) => {
                    mark_synced(conn, &SPEC, &[id])?;
                    out.duplicates += 1;
                    out.skipped.push(row.clone());
                    continue;
                }
                // 前の回に届いていた
                Err(e) if ready && already_sent(&e) => {}
                Err(e) => {
                    out.errors.push(format!("{DATA}(行{id}): {e}"));
                    failed.push(id);
                    if ready {
                        tried.push(id);
                    }
                    continue;
                }
            }
            mark_synced(conn, &SPEC, &[id])?;
            out.sent += 1;
        }
        Ok(())
    };
    let done = each();
    claim.tried(&tried);
    release(conn, &SPEC, &failed, &claim)?;
    done.map(|()| out)
}
