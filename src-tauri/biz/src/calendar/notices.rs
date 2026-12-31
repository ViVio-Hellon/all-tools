//! 送らずに取りやめた登録の知らせ(元: `calendar_app/sync/notices.py`)。確かめたと押されるまで出す

use chrono::{Datelike, Local};
use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::records::DATE_KEY;
use super::store::{get_meta, set_meta, Sql};
use crate::pyjson::{dumps, py_str};
use crate::pytime::strptime;
use crate::sqlite_toolkit::Row;

const KEY: &str = "skipped_duplicates";
const KEEP: usize = 30;

pub fn pending(conn: &Connection) -> Sql<Vec<J>> {
    Ok(match serde_json::from_str(&get_meta(conn, KEY)?) {
        Ok(J::Array(items)) => items,
        _ => Vec::new(),
    })
}

pub fn remember(conn: &Connection, rows: &[Row]) -> Sql<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut kept = pending(conn)?;
    let now = Local::now().format("%Y/%m/%d %H:%M").to_string();
    kept.extend(rows.iter().map(|r| {
        let text = |n: &str| r.get(n).py_str();
        json!({"date": text("日付"), "name": text("登録内容"), "code": text("識別コード"), "shift": text("直"), "at": now})
    }));
    set_meta(conn, KEY, &dumps(&J::Array(kept.split_off(kept.len().saturating_sub(KEEP)))))
}

pub fn acknowledge(conn: &Connection) -> Sql<usize> {
    let count = pending(conn)?.len();
    set_meta(conn, KEY, "[]").map(|()| count)
}

pub fn describe(items: &[J]) -> J {
    if items.is_empty() {
        return json!({"count": 0, "title": "", "text": ""});
    }
    let lines: Vec<String> = items.iter().map(|item| {
        let text = |k: &str| item.get(k).map_or_else(String::new, py_str);
        let date = text("date");
        let when = strptime(&date, DATE_KEY).map_or(date, |d| format!("{}月{}日", d.month(), d.day()));
        let shift = Some(text("shift")).filter(|t| !t.is_empty()).map_or_else(String::new, |t| format!("({t}直)"));
        format!("・{when} {}さんの休み{shift}", text("name"))
    }).collect();
    let text = format!("次の登録は、別の端末が先に同じ人・同じ日を登録していたため、取り込み元へ送りませんでした。\n\n{}\n\n\
                        いまカレンダーに出ているのは、先に届いた登録です。直や繋ぎが違う場合は、その日の登録を確かめて、\
                        削除してから登録し直してください。", lines.join("\n"));
    json!({"count": items.len(), "title": "送らなかった登録があります", "text": text.replace("**", "")})
}
