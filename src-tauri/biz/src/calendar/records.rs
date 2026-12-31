//! 手元DB の休み・連絡を読む・マス目の文にする(元: `calendar_app/repository.py` のうち、印刷に要る分)

use std::collections::HashMap;

use chrono::NaiveDate;
use rusqlite::{params_from_iter, Connection};

use super::view_rights::{allows, Rights};
use crate::pynum::{strip, Value};
use crate::sqlite_toolkit::{read_value, Row};

pub const DATE_KEY: &str = "%Y/%m/%d";
const REST: &str = "休み";
const OTHER: &str = "その他";
/// 連絡を残した班が分からない(前の版の)行に出す札
const NO_GROUP: &str = "(班なし)";

/// 全部の行。文字が UTF-8 でなければ失敗(Python と同じ)
pub(crate) fn rows(conn: &Connection, sql: &str, params: &[&str]) -> rusqlite::Result<Vec<Row>> {
    let mut statement = conn.prepare(sql)?;
    let names: Vec<String> = statement.column_names().into_iter().map(String::from).collect();
    let mut found = statement.query(params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(row) = found.next()? {
        let mut cells = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let cell = read_value(row.get_ref(i)?, &|b| std::str::from_utf8(b).ok().map(String::from));
            cells.push((name.clone(), cell.ok_or(rusqlite::Error::InvalidColumnType(i, name.clone(), rusqlite::types::Type::Text))?));
        }
        out.push(Row(cells));
    }
    Ok(out)
}

/// 休み管理の1行
#[derive(Debug, Clone, Default)]
pub struct DayRecord {
    pub kubun: String,
    pub naiyou: String,
    pub group: String,
    pub line: String,
    /// 連絡を残した班。前の版の行は空
    pub writer_group: String,
}

impl DayRecord {
    fn read(row: &Row) -> Self {
        // 後から足した列は、無い表でも読める(空のまま)
        let raw = |name: &str| row.get(name).text_or_empty();
        let trimmed = |name: &str| strip(&raw(name)).to_string();
        Self { kubun: raw("区分"), naiyou: raw("登録内容"), group: trimmed("班"), line: trimmed("ライン"), writer_group: trimmed("記入班") }
    }

    /// その登録をこの端末に見せるか
    pub fn shown(&self, my_line: &str, rights: &Rights) -> bool {
        allows(if self.kubun == REST { &rights.rest } else { &rights.comment }, &self.line, my_line)
    }
}

/// `start` から `end` までの登録を、日付の文字ごとに
pub fn month_records(conn: &Connection, start: NaiveDate, end: NaiveDate) -> rusqlite::Result<HashMap<String, Vec<DayRecord>>> {
    let key = |d: NaiveDate| d.format(DATE_KEY).to_string();
    let mut out: HashMap<String, Vec<DayRecord>> = HashMap::new();
    for row in rows(conn, "SELECT * FROM \"休み管理\" WHERE \"日付\" >= ? AND \"日付\" <= ? ORDER BY \"ID\"", &[&key(start), &key(end)])? {
        let day = match row.get("日付") {
            Value::Text(t) => t.clone(),
            _ => continue,
        };
        out.entry(day).or_default().push(DayRecord::read(&row));
    }
    Ok(out)
}

/// マス目に出す短い文。休みは1件1行、連絡は「ライン + 残した班」ごとに「コメント有」を1行
pub fn day_text(records: &[DayRecord], my_line: &str, rights: &Rights) -> String {
    let (mut lines, mut heads) = (Vec::new(), Vec::<String>::new());
    for rec in records.iter().filter(|r| r.shown(my_line, rights)) {
        let mut head = if rec.line.is_empty() { String::new() } else { format!("{}:", rec.line) };
        if rec.kubun == REST {
            if !rec.group.is_empty() {
                head += &format!("{}班:", rec.group);
            }
            lines.push(format!("{head}{} 休", rec.naiyou));
        } else if rec.kubun == OTHER {
            // 前の版の行は宛先の班しか無いので、「からの連絡」と読ませない
            head += &if rec.writer_group.is_empty() { NO_GROUP.to_string() } else { format!("{}班", rec.writer_group) };
            if !heads.contains(&head) {
                heads.push(head);
            }
        }
    }
    lines.extend(heads.into_iter().map(|h| format!("{h} コメント有")));
    lines.join("\n")
}
