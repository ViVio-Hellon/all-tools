//! 共有の中身を手元へ取り込む(元: `calendar_app/importer.py`)。
//!
//! 送っていない入力があるあいだは、手元を入れ替えない。入れ替えは1つにまとめて確定する

use std::path::Path;

use rusqlite::{Connection, ErrorCode};

use super::access;
use super::outbox::{mark, HISTORY as HISTORY_SPEC, REST as DATA_SPEC, SPECS};
use super::store::{begin_immediate, exec, find, now_string, rollback, sanitize, set_meta, whole, Sql, DATA, DATETIME, HISTORY, MEMBERS, STAMP, WRITER};
use super::{total_pending, records::DATE_KEY};
use crate::calendar_source_db::{connect, quote_identifier, SourceError, WAY_COPY};
use crate::inspection::words::cp932;
use crate::pynum::{strip, Value};
use crate::pyos::{self, file_name};
use crate::pystr::head;
use crate::pytime::strptime;
use crate::sqlite_toolkit::{error_text, Row};

/// 取り込めなかった理由
#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    /// 送っていない入力がある
    Pending(String),
    /// 手元DB が使えない(`busy` なら、ほかの処理が使っているだけ)
    Local { text: String, operational: bool },
    Source(String),
    /// 表が無い・形が違う・ファイルを読めない
    Bad(String),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Pending(t) | Self::Local { text: t, .. } | Self::Source(t) | Self::Bad(t)) = self;
        f.write_str(t)
    }
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        // Python の sqlite3.OperationalError(値の重なり・壊れたファイル は違う)
        let operational = !matches!(&e, rusqlite::Error::SqliteFailure(f, _)
            if matches!(f.code, ErrorCode::ConstraintViolation | ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase | ErrorCode::TypeMismatch));
        Self::Local { text: error_text(&e), operational }
    }
}
impl From<SourceError> for Fail {
    fn from(e: SourceError) -> Self {
        Self::Source(e.to_string())
    }
}

pub fn date_key(value: &Value) -> String {
    let text = sanitize(value);
    strptime(head(&text, 10), "%Y-%m-%d").map_or(text, |d| d.format(DATE_KEY).to_string())
}

fn datetime_text(value: &Value) -> String {
    let text = sanitize(value);
    let found = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"].iter().find_map(|f| strptime(&text, f));
    found.map_or(text, |d| d.format(DATETIME).to_string())
}

type Put = fn(&Value) -> String;

/// 番号の付いた表を入れ替える
fn replace_numbered(conn: &Connection, table: &str, columns: &[(&str, Put)], rows: &[Row]) -> Sql<usize> {
    exec(conn, &format!("DELETE FROM \"{table}\""), &[])?;
    let names: Vec<String> = columns.iter().map(|(n, _)| format!("\"{n}\"")).collect();
    let sql = format!("INSERT INTO \"{table}\" (\"ID\",\"access_id\",{}) VALUES (?,?{})", names.join(","), ",?".repeat(columns.len()));
    let mut top = None;
    for row in rows {
        let id = match row.get("ID") {
            Value::Int(n) => {
                top = top.max(Some(*n));
                Value::Int(*n)
            }
            _ => Value::Null,
        };
        let mut values = vec![id.clone(), id];
        values.extend(columns.iter().map(|(n, read)| Value::Text(read(row.get(n)))));
        exec(conn, &sql, &values)?;
    }
    if let Some(top) = top {
        // 次に手元で足す番号が、共有の番号と重ならないように
        let (n, name) = (Value::Int(top), Value::from(table));
        if exec(conn, "UPDATE \"sqlite_sequence\" SET \"seq\"=? WHERE \"name\"=? AND \"seq\"<?", &[n.clone(), name.clone(), n.clone()])? == 0
            && find(conn, "SELECT 1 FROM \"sqlite_sequence\" WHERE \"name\"=?", std::slice::from_ref(&name))?.is_empty()
        {
            exec(conn, "INSERT INTO \"sqlite_sequence\" (\"name\",\"seq\") VALUES (?,?)", &[name, n])?;
        }
    }
    Ok(rows.len())
}

const MEMBER_COLUMNS: [&str; 6] = ["管理番号", "苗字", "班", "名前", "読み", "担当ライン"];

fn replace_members<'a>(conn: &Connection, rows: impl Iterator<Item = Vec<String>> + 'a) -> Sql<usize> {
    exec(conn, &format!("DELETE FROM \"{MEMBERS}\""), &[])?;
    let mut n = 0;
    for row in rows.filter(|r| !r[0].is_empty()) {
        let values: Vec<Value> = row.into_iter().map(Value::Text).collect();
        exec(conn, &format!("INSERT OR REPLACE INTO \"{MEMBERS}\" (\"管理番号\",\"苗字\",\"班\",\"名前\",\"読み\",\"担当ライン\") VALUES (?,?,?,?,?,?)"), &values)?;
        n += 1;
    }
    Ok(n)
}

fn replace_table(conn: &Connection, table: &str, rows: &[Row]) -> Sql<usize> {
    match table {
        DATA => replace_numbered(conn, DATA, &[("日付", date_key), ("区分", sanitize), ("登録内容", sanitize), ("識別コード", sanitize), ("直", sanitize),
            ("残業者", sanitize), ("早出者", sanitize), ("班", sanitize), ("ライン", sanitize), (WRITER, sanitize), (STAMP, datetime_text)], rows),
        HISTORY => replace_numbered(conn, HISTORY, &[("削除日時", datetime_text), ("削除実行者", sanitize), ("対象日付", date_key), ("区分", sanitize),
            ("登録内容", sanitize), ("識別コード", sanitize), ("班", sanitize), ("ライン", sanitize)], rows),
        MEMBERS => replace_members(conn, rows.iter().map(|r| MEMBER_COLUMNS.iter().map(|n| sanitize(r.get(n))).collect())),
        _ => access::import(conn, rows),
    }
}

/// 取り込んだ結果を画面に出す文
fn describe(target: &Path, tables: &[(&str, usize)], skipped: &[&str], way: &str) -> String {
    let parts: Vec<String> = tables.iter().map(|(n, c)| format!("{n}: {c} 件")).collect();
    let mut text = format!("{} から取り込み -> {}", file_name(target), parts.join(", "));
    if !skipped.is_empty() {
        text += &format!(" / 見つからなかったテーブル: {}", skipped.join(", "));
    }
    if way == WAY_COPY {
        text += "\n注意: 共有の上で直接開けなかったため、手元へ写して読みました。直前の更新が含まれていない可能性があります。";
    }
    text
}

/// 共有のファイルにある表を全部取り込む。`force` なら、送っていない入力を捨てて入れ替える
pub fn import_source(conn: &Connection, target: &Path, force: bool) -> Result<String, Fail> {
    total_pending(conn)?;
    let (mut shot, mut skipped) = (Vec::new(), Vec::new());
    let source = connect(target, true)?;
    source.reading(|s| -> Result<(), Fail> {
        let there = s.table_names()?;
        for table in [DATA, HISTORY, MEMBERS, access::TABLE] {
            if there.iter().any(|t| t == table) {
                shot.push((table, s.query(&format!("SELECT * FROM {}", quote_identifier(table)?), &[])?));
            } else {
                skipped.push(table);
            }
        }
        Ok(())
    })?;
    let way = source.way;
    drop(source);
    begin_immediate(conn)?;
    let done = put_all(conn, target, &shot, force).and_then(|t| Ok(conn.execute_batch("COMMIT").map(|()| t)?));
    if done.is_err() {
        rollback(conn);
    }
    Ok(describe(target, &done?, &skipped, way))
}

fn put_all<'a>(conn: &Connection, target: &Path, shot: &[(&'a str, Vec<Row>)], force: bool) -> Result<Vec<(&'a str, usize)>, Fail> {
    let replaced: Vec<_> = SPECS.into_iter().filter(|s| shot.iter().any(|(t, _)| *t == s.table)).collect();
    if !replaced.is_empty() && !force {
        // 読んでいるあいだに登録が入ることがある
        let left = total_pending(conn)?;
        if left > 0 {
            return Err(Fail::Pending(format!("取り込み元へ未送信の変更が {left} 件あります。\n先に同期してから取り込み直すか、変更を破棄する場合は force=True を指定してください。")));
        }
    }
    let mut tables = Vec::new();
    for (table, rows) in shot {
        if let Some(spec) = SPECS.into_iter().find(|s| s.table == *table) {
            exec(conn, "DELETE FROM \"Access同期記録\" WHERE \"テーブル名\"=?", &[spec.view.into()])?;
        }
        exec(conn, "DELETE FROM \"_pending_deletes\" WHERE \"table_name\"=?", &[(*table).into()])?;
        tables.push((*table, replace_table(conn, table, rows)?));
    }
    // いま取り込んだ行は、送り終えたものとして扱う
    for spec in replaced {
        let ids = find(conn, &format!("SELECT \"ID\" FROM \"{}\"", spec.view), &[])?;
        let ids: Vec<i64> = ids.iter().map(super::outbox::id_of).collect();
        mark(conn, spec, &ids)?;
    }
    set_meta(conn, "last_import_at", &now_string())?;
    set_meta(conn, "last_import_source", &target.display().to_string())?;
    Ok(tables)
}

/// マスタの表を1つだけ取り込む(班員名簿・アクセス権限)
pub fn import_table(conn: &Connection, target: &Path, table: &str) -> Result<usize, Fail> {
    if [DATA_SPEC.table, HISTORY_SPEC.table].contains(&table) {
        return Err(Fail::Bad(format!("{table} は取り込み元へ書き戻す表なので、単独での取り込み直しはできません (import_source を使ってください)")));
    }
    if ![MEMBERS, access::TABLE].contains(&table) {
        return Err(Fail::Bad(format!("取り込みに対応していない表です: {table}")));
    }
    let rows = {
        let source = connect(target, true)?;
        if !source.has_table(table)? {
            return Err(Fail::Bad(format!("{} に {table} 表がありません", file_name(target))));
        }
        source.query(&format!("SELECT * FROM {}", quote_identifier(table)?), &[])?
    };
    whole(conn, || Ok(replace_table(conn, table, &rows)?))
}

/// Python の `str.splitlines()`
fn lines(text: &str) -> Vec<&str> {
    let (mut out, mut rest) = (Vec::new(), text);
    while !rest.is_empty() {
        let at = rest.find(['\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}']);
        let Some(at) = at else {
            out.push(rest);
            break;
        };
        out.push(&rest[..at]);
        let mark = if rest[at..].starts_with("\r\n") { 2 } else { rest[at..].chars().next().map_or(1, char::len_utf8) };
        rest = &rest[at + mark..];
    }
    out
}

/// Python の `csv.reader`(既定の決まり)
fn csv_rows(lines: &[&str]) -> Vec<Vec<String>> {
    let (mut out, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let mut quoted = false;
    for line in lines {
        // 囲みの途中で行が終わったら、次の行へ続く
        let mut fresh = !quoted;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if quoted {
                match c {
                    '"' if chars.peek() == Some(&'"') => cell.push(chars.next().unwrap()),
                    '"' => quoted = false,
                    c => cell.push(c),
                }
                continue;
            }
            match c {
                ',' => {
                    row.push(std::mem::take(&mut cell));
                    fresh = true;
                    continue;
                }
                '"' if fresh => quoted = true,
                c => cell.push(c),
            }
            fresh = false;
        }
        if !quoted {
            if !(line.is_empty() && row.is_empty() && cell.is_empty()) {
                row.push(std::mem::take(&mut cell));
            }
            out.push(std::mem::take(&mut row));
        }
    }
    if quoted {
        row.push(cell);
        out.push(row);
    }
    out
}

/// 班員名簿の CSV。見出しがあれば名前で、無ければ並びで読む
pub fn import_members_csv(conn: &Connection, path: &Path) -> Result<usize, Fail> {
    let raw = std::fs::read(path).map_err(|e| Fail::Bad(pyos::error_text(&e, path)))?;
    let text = match std::str::from_utf8(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)) {
        Ok(t) => t.to_string(),
        Err(_) => cp932(&raw).ok_or_else(|| Fail::Bad(format!("文字コードを判別できませんでした: {}", path.display())))?,
    };
    let rows = csv_rows(&lines(&text.replace("\r\n", "\n").replace('\r', "\n")));
    let Some(first) = rows.first() else {
        return Ok(0);
    };
    let header: Vec<&str> = first.iter().map(|c| strip(c)).collect();
    let at: Vec<Option<usize>> = MEMBER_COLUMNS.iter().map(|n| header.iter().position(|h| h == n)).collect();
    let body = if at.iter().any(Option::is_some) { &rows[1..] } else { &rows[..] };
    whole(conn, || {
        Ok(replace_members(conn, body.iter().map(|row| {
            at.iter().enumerate().map(|(i, p)| row.get(p.unwrap_or(i)).map_or_else(String::new, |c| sanitize(&c.as_str().into()))).collect()
        }))?)
    })
}
