//! 手元の行を共有へ送る(元: `calendar_app/dbkit/outbox_sync.py`)。
//!
//! 送る前に「送信中」と送信ID を手元に残し、共有には送信ID の一意の索引を張る。途中で通信が切れて
//! 届いたか分からなくても、同じ送信ID で送り直せば、共有の側が2行目を断る

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use rusqlite::Connection;

use super::store::{begin_immediate, exec, find, rollback, whole, Sql};
use crate::calendar_source_db::{is_duplicate_error, is_transient_error, quote_identifier, SourceConnection, SourceError, Source};
use crate::inspection::out::random_below;
use crate::log;
use crate::pynum::Value;
use crate::sqlite_toolkit::{error_text, Row};

const NAME: &str = "outbox_sync";
pub const OP_ID: &str = "送信ID";
const SENDING: &str = "送信中";
const DONE: &str = "済";
const STALE: &str = "-10 minutes";
/// 放した予約の時刻。次の回にすぐ拾い直す
const RETRY_NOW: &str = "";

/// 送る表
pub struct Spec {
    /// 手元の送信用の見え方
    pub view: &'static str,
    /// 共有の表
    pub table: &'static str,
}

pub const REST: Spec = Spec { view: "休み管理_送信用", table: "休み管理" };
pub const HISTORY: Spec = Spec { view: "削除履歴_送信用", table: "削除履歴" };
pub const SPECS: [&Spec; 2] = [&REST, &HISTORY];

/// まだ送っていない行の数
pub fn unsent(conn: &Connection, spec: &Spec) -> Sql<i64> {
    let sql = format!("SELECT COUNT(*) FROM [{}] WHERE [ID] NOT IN (SELECT 行ID FROM [Access同期記録] WHERE テーブル名 = ? AND 状態 = ?)", spec.view);
    match conn.query_row(&sql, [spec.view, DONE], |r| r.get(0)) {
        Err(e) if error_text(&e).to_lowercase().contains("no such table") => Ok(0),
        other => other,
    }
}

fn record(conn: &Connection, spec: &Spec, id: i64, state: &str) -> Sql<Option<Row>> {
    let sql = "SELECT \"送信ID\" FROM \"Access同期記録\" WHERE \"テーブル名\"=? AND \"行ID\"=? AND \"状態\"=?";
    Ok(find(conn, sql, &[spec.view.into(), Value::Int(id), state.into()])?.into_iter().next())
}

/// 送っている途中の行の送信ID。途中でなければ None
pub fn sending_op_id(conn: &Connection, spec: &Spec, id: i64) -> Sql<Option<String>> {
    Ok(record(conn, spec, id, SENDING)?.map(|r| r.get(OP_ID).text_or_empty()))
}
pub fn was_sent(conn: &Connection, spec: &Spec, id: i64) -> Sql<bool> {
    Ok(record(conn, spec, id, DONE)?.is_some())
}

/// 送ると決めた行と、その送信ID
#[derive(Default)]
pub struct Claim {
    pub rows: Vec<Row>,
    ids: HashMap<i64, String>,
    /// 一度でも送ろうとした(届いているかもしれない)行。送信ID を捨てない
    reclaimed: HashSet<i64>,
}

impl Claim {
    pub fn op_id(&self, id: i64) -> Value {
        self.ids.get(&id).map_or(Value::Null, |t| t.as_str().into())
    }
    /// 送って失敗の返事が来た行。書き終わる瞬間に通信が切れると、届いていても失敗で返る。
    /// 失敗の言い方では見分けない(見分け損なうと、同じ登録が2行になる)
    pub fn tried(&mut self, ids: &[i64]) {
        self.reclaimed.extend(ids);
    }
    pub fn all(&self) -> Vec<i64> {
        self.ids.keys().copied().collect()
    }
}

/// 重ならない番号(Python の `uuid4().hex`)
fn new_id() -> String {
    let mut raw = [0u8; 16];
    raw.iter_mut().for_each(|b| *b = random_below(256) as u8);
    raw[6] = raw[6] & 0x0f | 0x40;
    raw[8] = raw[8] & 0x3f | 0x80;
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

fn int(v: &Value) -> i64 {
    if let Value::Int(n) = v { *n } else { 0 }
}

/// 送る行を決めて「送信中」にする。ほかの処理と同じ行を取り合わないように、書き込みの錠を取って行う
pub fn claim(conn: &Connection, spec: &Spec) -> Sql<Claim> {
    begin_immediate(conn)?;
    let taken = take(conn, spec).and_then(|c| conn.execute_batch("COMMIT").map(|()| c));
    if taken.is_err() {
        rollback(conn);
    }
    taken
}

fn take(conn: &Connection, spec: &Spec) -> Sql<Claim> {
    let mut out = Claim::default();
    let stale = find(conn, "SELECT 行ID, 送信ID, 同期日時 FROM [Access同期記録] WHERE テーブル名 = ? AND 状態 = ? AND 同期日時 < datetime('now','localtime',?)",
                     &[spec.view.into(), SENDING.into(), STALE.into()])?;
    for row in &stale {
        let (id, given) = (int(row.get("行ID")), row.get(OP_ID).text_or_empty());
        let op = if given.is_empty() { new_id() } else { given };
        exec(conn, "UPDATE [Access同期記録] SET 送信ID = ?, 同期日時 = datetime('now','localtime') WHERE テーブル名 = ? AND 行ID = ?",
             &[op.as_str().into(), spec.view.into(), Value::Int(id)])?;
        out.ids.insert(id, op);
        out.reclaimed.insert(id);
    }
    let left = stale.iter().filter(|r| r.get("同期日時").text_or_empty() != RETRY_NOW).count();
    if left > 0 {
        log::warn(NAME, &format!("{}: 送信中のまま残っていた予約を{left}件拾い直します(同じ送信IDで再送するので取り込み元側が重複を弾きます)", spec.view));
    }
    let fresh = find(conn, &format!("SELECT [ID] AS 行ID FROM [{}] WHERE [ID] NOT IN (SELECT 行ID FROM [Access同期記録] WHERE テーブル名 = ?)", spec.view), &[spec.view.into()])?;
    for row in &fresh {
        let (id, op) = (int(row.get("行ID")), new_id());
        exec(conn, "INSERT INTO [Access同期記録] (テーブル名, 行ID, 送信ID, 状態) VALUES (?, ?, ?, ?)",
             &[spec.view.into(), Value::Int(id), op.as_str().into(), SENDING.into()])?;
        out.ids.insert(id, op);
    }
    if !out.ids.is_empty() {
        // 番号は数なので、そのまま並べる(`?` の数の上限に当たらない)
        let ids: Vec<String> = out.ids.keys().map(i64::to_string).collect();
        out.rows = find(conn, &format!("SELECT * FROM [{}] WHERE [ID] IN ({}) ORDER BY [ID]", spec.view, ids.join(",")), &[])?;
    }
    Ok(out)
}

/// 送り終えた印を付ける
pub fn mark_synced(conn: &Connection, spec: &Spec, ids: &[i64]) -> Sql<()> {
    whole(conn, || mark(conn, spec, ids))
}

/// 印を付けるだけ(確定は呼んだ側)
pub fn mark(conn: &Connection, spec: &Spec, ids: &[i64]) -> Sql<()> {
    for id in ids {
        exec(conn, "INSERT INTO [Access同期記録] (テーブル名, 行ID, 状態) VALUES (?, ?, ?) \
                    ON CONFLICT(テーブル名, 行ID) DO UPDATE SET 状態 = excluded.状態, 同期日時 = datetime('now','localtime')",
             &[spec.view.into(), Value::Int(*id), DONE.into()])?;
    }
    Ok(())
}

/// その送信ID が共有にもう入っている、と断られたか(= 前の送信が届いていた)。ほかの決まりで断られたものは含めない
pub fn already_sent(e: &SourceError) -> bool {
    let text = e.to_string();
    is_duplicate_error(&text) && text.contains(OP_ID)
}

/// 送れなかった行を放す。一度でも送ろうとした行は、同じ送信ID のまま次の回にすぐ送り直す
pub fn release(conn: &Connection, spec: &Spec, ids: &[i64], claim: &Claim) -> Sql<()> {
    if ids.is_empty() {
        return Ok(());
    }
    whole(conn, || {
        for id in ids {
            let target = [spec.view.into(), Value::Int(*id), SENDING.into()];
            if claim.reclaimed.contains(id) {
                let [a, b, c] = target;
                exec(conn, "UPDATE [Access同期記録] SET 同期日時 = ? WHERE テーブル名 = ? AND 行ID = ? AND 状態 = ?", &[RETRY_NOW.into(), a, b, c])?;
            } else {
                exec(conn, "DELETE FROM [Access同期記録] WHERE テーブル名 = ? AND 行ID = ? AND 状態 = ?", &target)?;
            }
        }
        Ok(())
    })
}

/// 送信ID を足せないと分かった表(毎回は試さない)
static REFUSED: LazyLock<Mutex<HashSet<(String, &'static str)>>> = LazyLock::new(Mutex::default);

/// 形を変える文。できた・できない・いまは分からない(None)
fn try_ddl(source: &SourceConnection, sql: &str, label: &str) -> Option<bool> {
    match source.execute(sql, &[]) {
        Ok(_) => {
            log::info(NAME, &format!("{label}: 完了しました"));
            Some(true)
        }
        Err(e) => {
            let text = e.to_string();
            if is_transient_error(&text) {
                log::info(NAME, &format!("{label}: いまはできません(次回再試行): {text}"));
                return None;
            }
            let low = text.to_lowercase();
            if low.contains("duplicate column") || low.contains("already exists") {
                return Some(true);
            }
            log::warn(NAME, &format!("{label}: できませんでした(送信IDによる重複防止なしで送信を続けます): {text}"));
            Some(false)
        }
    }
}

/// 共有の表に、送信ID の列と一意の索引をそろえる。そろわない共有なら false(重複防止なしで送る)
pub fn ensure_op_id(source: &SourceConnection, spec: &Spec) -> Source<bool> {
    let failed = |t: String| SourceError::Failed(t);
    let (key, index, table) = ((source.path.display().to_string(), spec.table), format!("IX_{}_{OP_ID}", spec.table), spec.table);
    let shape = source.columns(table).and_then(|c| {
        let column = c.iter().any(|c| c == OP_ID);
        Ok((column, column && source.has_index(&index)?))
    });
    let (has_column, has_index) = shape.map_err(|e| failed(format!("{table} の形を読めません(今回は送りません): {e}")))?;
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if has_index {
        refused.remove(&key);
        return Ok(true);
    }
    if refused.contains(&key) {
        return Ok(false);
    }
    let (quoted, op) = (quote_identifier(table)?, quote_identifier(OP_ID)?);
    let column = if has_column {
        true
    } else {
        try_ddl(source, &format!("ALTER TABLE {quoted} ADD COLUMN {op} TEXT"), &format!("{table} への {OP_ID} 列の追加"))
            .ok_or_else(|| failed(format!("{table} に {OP_ID} 列を足せるか、いまは分かりません(今回は送りません)")))?
    };
    let sql = format!("CREATE UNIQUE INDEX IF NOT EXISTS {} ON {quoted} ({op})", quote_identifier(&index)?);
    let indexed = try_ddl(source, &sql, &format!("{table} への一意インデックスの作成"))
        .ok_or_else(|| failed(format!("{table} の一意インデックスを作れるか、いまは分かりません(今回は送りません)")))?;
    if !(column && indexed) {
        refused.insert(key);
    }
    Ok(column && indexed)
}

/// 1行の、番号でない欄
pub fn values_of(row: &Row) -> Vec<(&str, Value)> {
    row.0.iter().filter(|(k, _)| k != "ID").map(|(k, v)| (k.as_str(), v.clone())).collect()
}
pub fn id_of(row: &Row) -> i64 {
    int(row.get("ID"))
}

/// そのまま送る表(削除履歴)。送った数を返す。送れない理由は `errors` へ
pub fn write_back(conn: &Connection, source: &SourceConnection, spec: &Spec, errors: &mut Vec<String>) -> Sql<usize> {
    let mut claim = match claim(conn, spec) {
        Ok(c) => c,
        Err(e) => {
            errors.push(format!("{}: {}", spec.view, error_text(&e)));
            return Ok(0);
        }
    };
    if claim.rows.is_empty() {
        return Ok(0);
    }
    let ready = match ensure_op_id(source, spec) {
        Ok(r) => r,
        Err(e) => {
            release(conn, spec, &claim.all(), &claim)?;
            log::warn(NAME, &format!("{}: {e}", spec.view));
            errors.push(format!("{}: {e}", spec.table));
            return Ok(0);
        }
    };
    let (mut sent, mut failed) = (0, Vec::new());
    let mut each = || -> Sql<()> {
        for row in &claim.rows {
            let id = id_of(row);
            let mut values = values_of(row);
            if ready {
                values.push((OP_ID, claim.op_id(id)));
            }
            if let Err(e) = source.insert(spec.table, &values) {
                if ready && already_sent(&e) {
                    log::info(NAME, &format!("{} 行{id} は既に届いていました(送信ID重複)", spec.table));
                } else {
                    log::warn(NAME, &format!("{} の1行を送れませんでした: {e}", spec.table));
                    errors.push(format!("{}(行{id}): {e}", spec.table));
                    failed.push(id);
                    continue;
                }
            }
            mark_synced(conn, spec, &[id])?;
            sent += 1;
        }
        Ok(())
    };
    let done = each();
    if ready {
        claim.tried(&failed);
    }
    release(conn, spec, &failed, &claim)?;
    done.map(|()| sent)
}
