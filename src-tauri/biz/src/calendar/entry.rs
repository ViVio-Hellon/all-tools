//! 休み・連絡の登録と削除(元: `app/routes/calendar.py`)。
//!
//! 確かめる → 書く を、手元DB の書き込みの錠を取って1つにまとめる。同じ送信(`submit_id`)は1回だけ書く

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use chrono::{Datelike, NaiveDate};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::records::{DayRecord, OTHER, REST, UNREGISTERED};
use super::screens::{self, mark, parse_date, Eyes};
use super::store::{self, begin_immediate, exists_record, line_groups, rollback, save_record, workers, New};
use super::Business;
use crate::inspection::conf::truthy;
use crate::log;
use crate::pyjson::py_str;
use crate::pynum::{py_int, strip};
use crate::pystr::head;
use crate::sqlite_toolkit::{error_text, is_lock_error};

const NAME: &str = "app.routes.calendar";
pub type Body = Map<String, J>;
/// 状態の番号と本文。`Err` は思わぬ失敗
pub type Answer = Result<(u16, J), String>;

pub(super) fn refuse(status: u16, code: &str, message: impl Into<String>) -> (u16, J) {
    (status, json!({"error": {"code": code, "message": message.into()}}))
}
fn bad(message: &str) -> Answer {
    Ok(refuse(400, "bad_request", message))
}
fn text(body: &Body, key: &str) -> String {
    body.get(key).map_or_else(String::new, |v| strip(&py_str(v)).to_string())
}
/// `int(値)`
pub(super) fn int(v: &J) -> Option<i64> {
    match v {
        J::Bool(b) => Some((*b).into()),
        J::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        J::String(t) => py_int(t),
        _ => None,
    }
}

/// 受けた送信の番号(500件・6時間まで)
#[derive(Default)]
pub struct Seen(VecDeque<(String, Instant)>);

impl Seen {
    const MAX: usize = 500;
    const TTL: Duration = Duration::from_secs(6 * 3600);

    fn has(&mut self, id: &str) -> bool {
        while self.0.front().is_some_and(|(_, at)| at.elapsed() > Self::TTL || self.0.len() > Self::MAX) {
            self.0.pop_front();
        }
        !id.is_empty() && self.0.iter().any(|(k, _)| k == id)
    }
    fn add(&mut self, id: &str) {
        if !id.is_empty() {
            self.0.push_back((id.into(), Instant::now()));
        }
    }
    fn forget(&mut self, id: &str) {
        self.0.retain(|(k, _)| k != id);
    }
}

fn busy(why: &str) -> Answer {
    log::warn(NAME, &format!("手元が使用中のため登録を断りました: {why}"));
    Ok(refuse(503, "busy", "いま取り込み中のため、まだ登録していません。入力はそのまま残してあります。少し待ってから、もう一度「登録する」を押してください。"))
}

/// 書いている途中の失敗。混んでいるだけなら断る
fn stopped(conn: &Connection, why: String) -> Answer {
    rollback(conn);
    if is_lock_error(&why) { busy(&why) } else { Err(why) }
}

impl Business {
    fn no_source(&self) -> Option<Answer> {
        (!self.service.configured()).then(|| Ok(refuse(422, "no_source",
            "取り込み元(連絡帳)が見つからないため、登録できません。\n設定画面の「参照パス」で保存用DBのフォルダを指定してください。")))
    }

    pub fn rest(&self, body: &Body, today: NaiveDate) -> Answer {
        if let Some(no) = self.no_source() {
            return no;
        }
        let (Some(day), code) = (parse_date(&text(body, "date")), text(body, "code")) else {
            return bad("日付と作業者を指定してください。");
        };
        if code.is_empty() {
            return bad("日付と作業者を指定してください。");
        }
        let conn = self.open()?;
        let Some(who) = workers(&conn, &self.local.my_line()).map_err(|e| error_text(&e))?.into_iter().find(|w| w.code == code) else {
            return Ok(refuse(422, "not_listed", "その作業者は選べません。ライン設定と班員名簿を確認してください。"));
        };
        let (mut shift, mut overtime, mut early) = Default::default();
        if !who.is_day_shift() {
            shift = text(body, "shift");
            if !["1", "2", "3"].contains(&shift.as_str()) {
                return Ok(refuse(422, "shift_required", "直を選択してください。"));
            }
            let or = |k: &str| Some(text(body, k)).filter(|t| !t.is_empty()).unwrap_or_else(|| UNREGISTERED.into());
            (overtime, early) = (or("overtime"), or("early"));
        }
        self.register(&conn, body, day, today, &format!("{} さんの休みを登録しました", who.name), || {
            if exists_record(&conn, day, &who.code).map_err(|e| error_text(&e))? {
                return Ok(Some(refuse(409, "already_registered", format!("{} さんは既に登録済みです。", who.name))));
            }
            save_record(&conn, day, &New { kubun: REST, naiyou: &who.name, code: &who.code, shift: &shift, overtime: &overtime, early: &early,
                                           group: &who.group, line: &who.line, writer: "" })?;
            log::info(NAME, &format!("休みを登録しました: {day} {}({})", who.name, who.code));
            Ok(None)
        })
    }

    pub fn comment(&self, body: &Body, today: NaiveDate) -> Answer {
        if let Some(no) = self.no_source() {
            return no;
        }
        let (day, line, group, note) = (parse_date(&text(body, "date")), text(body, "line"), text(body, "group"), text(body, "text"));
        let Some(day) = day.filter(|_| !line.is_empty() && !group.is_empty()) else {
            return bad("日付とライン・班を指定してください。");
        };
        if note.is_empty() {
            return Ok(refuse(422, "empty_text", "連絡の内容を入力してください。"));
        }
        let mine = self.local.my_line();
        if line != mine && !self.local.rights(&mine).choose {
            return Ok(refuse(422, "line_locked", if mine.is_empty() {
                "この端末のラインが決まっていないため、連絡を登録できません。\n設定画面でこの端末のラインを選んでください。".to_string()
            } else {
                format!("この端末({mine})からは、ほかのライン({line})へ連絡を登録できません。\n\
                         ラインを選べるのは作業長の端末(カレンダーマスタの閲覧権限で「宛先を選べる」の端末)だけです。")
            }));
        }
        let conn = self.open()?;
        if !line_groups(&conn).map_err(|e| error_text(&e))?.iter().any(|(l, g)| *l == line && *g == group) {
            return Ok(refuse(422, "not_listed", "そのライン・班の組み合わせはありません。"));
        }
        self.register(&conn, body, day, today, &format!("{line} {group}班からの連絡を登録しました"), || {
            save_record(&conn, day, &New { kubun: OTHER, naiyou: &note, code: "-", group: &group, line: &line, writer: &group, ..New::default() })?;
            log::info(NAME, &format!("連絡を登録しました: {day} {line} {group}班から"));
            Ok(None)
        })
    }

    fn register(&self, conn: &Connection, body: &Body, day: NaiveDate, today: NaiveDate, message: &str,
                save: impl FnOnce() -> Result<Option<(u16, J)>, String>) -> Answer {
        let id = body.get("submit_id").filter(|v| truthy(Some(v))).map_or_else(String::new, |v| head(strip(&py_str(v)), 80).to_string());
        if let Err(e) = begin_immediate(conn) {
            return busy(&error_text(&e));
        }
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if seen.has(&id) {
            drop(seen);
            rollback(conn);
            log::info(NAME, &format!("同じ送信の送り直しを受けました(書かずに返します): {id}"));
            return self.after_change(conn, day, today, message);
        }
        seen.add(&id);
        drop(seen);
        let forget = || self.seen.lock().unwrap_or_else(|e| e.into_inner()).forget(&id);
        let done = save().and_then(|no| if no.is_some() { Ok(no) } else { conn.execute_batch("COMMIT").map(|()| None).map_err(|e| error_text(&e)) });
        match done {
            Ok(None) => self.after_change(conn, day, today, message),
            Ok(Some(no)) => {
                rollback(conn);
                forget();
                Ok(no)
            }
            Err(why) => {
                forget();
                stopped(conn, why)
            }
        }
    }

    pub fn delete(&self, body: &Body, today: NaiveDate) -> Answer {
        if let Some(no) = self.no_source() {
            return no;
        }
        let given = body.get("ids").and_then(J::as_array).filter(|l| !l.is_empty());
        let (Some(day), Some(given)) = (parse_date(&text(body, "date")), given) else {
            return bad("削除する項目を選択してください。");
        };
        let Some(ids) = given.iter().map(int).collect::<Option<Vec<i64>>>() else {
            return bad("削除する項目の指定が正しくありません。");
        };
        let mut marks = HashMap::new();
        for (k, v) in body.get("marks").and_then(J::as_object).into_iter().flatten() {
            let Some(id) = py_int(k) else {
                return bad("削除する項目の指定が正しくありません。");
            };
            marks.insert(id, py_str(v));
        }
        let conn = self.open()?;
        if let Err(e) = begin_immediate(&conn) {
            return busy(&error_text(&e));
        }
        let mine = self.local.my_line();
        let rights = self.local.rights(&mine);
        let count = match store::day_records(&conn, day) {
            Err(e) => return stopped(&conn, error_text(&e)),
            Ok(records) => {
                if let Some(no) = refuse_delete(&records, &ids, &marks, &Eyes { line: &mine, rights: &rights }) {
                    rollback(&conn);
                    return Ok(no);
                }
                match store::delete_records(&conn, &ids, &self.local.boot.operator) {
                    Ok(n) => n,
                    Err(e) => return stopped(&conn, error_text(&e)),
                }
            }
        };
        log::info(NAME, &format!("削除しました: {day} 件数={count}"));
        self.after_change(&conn, day, today, &format!("{count} 件を削除しました"))
    }

    fn after_change(&self, conn: &Connection, day: NaiveDate, today: NaiveDate, message: &str) -> Answer {
        self.service.request(false);
        let mine = self.local.my_line();
        let rights = self.local.rights(&mine);
        let eyes = Eyes { line: &mine, rights: &rights };
        let views = screens::month(conn, day.year().into(), day.month().into(), today, &eyes).and_then(|m| Ok((m, screens::day(conn, day, &eyes)?)));
        let (mut out, shown) = views.map_err(|e| error_text(&e))?;
        out["sync"] = self.service.to_json(today);
        out["message"] = message.into();
        out["day"] = shown;
        Ok((200, out))
    }
}

/// 消せない理由。画面で見たものと違う・ほかのラインのもの
fn refuse_delete(records: &[DayRecord], ids: &[i64], marks: &HashMap<i64, String>, eyes: &Eyes) -> Option<(u16, J)> {
    let found: Vec<&DayRecord> = ids.iter().filter_map(|id| records.iter().find(|r| r.id == *id)).collect();
    if found.len() < ids.len() {
        return Some(refuse(409, "gone", "選んだ項目は既に削除されています。画面を更新してからやり直してください。"));
    }
    if found.iter().any(|r| marks.get(&r.id).is_some_and(|m| *m != mark(r))) {
        return Some(refuse(409, "gone", "選んだ項目の内容が変わっています。画面を更新してからやり直してください。"));
    }
    if found.iter().any(|r| !eyes.sees(r)) {
        let mine = if eyes.line.is_empty() { "ライン未設定" } else { eyes.line };
        return Some(refuse(403, "not_your_line", format!("この端末({mine})からは、ほかのラインの登録は削除できません。\
                                                          ほかのラインの登録を消すのは、作業長の端末か、そのラインの端末です。")));
    }
    None
}
