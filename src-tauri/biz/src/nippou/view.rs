//! 見るだけの画面への答え(日3)。答えは `{view: 画面の中身}`。足りない集計を作る決まりが要るときは `{lacking: true}`、
//! ほかのラインの控えが無いときは `{missing: true}`

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use super::store::Done;
use super::summary::{day, Reading, Seen, Stop};
use super::{agg, code99, dashboard, text};
use crate::{connection, line_names};

fn told(found: Seen<J>) -> Done<J> {
    match found {
        Ok(view) => Ok(json!({"view": view})),
        Err(Stop::Lacking) => Ok(json!({"lacking": true})),
        Err(Stop::Missing) => Ok(json!({"missing": true})),
        Err(Stop::Failed(why)) => Err(why),
    }
}

fn open(given: &J) -> Seen<Reading> {
    if given["copied"] == true && !any_there(&given["places"])? {
        return Err(Stop::Missing);
    }
    Ok(Reading::open(given, text(given, "line"))?)
}

/// 集計の画面
pub fn agg(given: &J, now: NaiveDateTime) -> Done<J> {
    let (start, end) = (day(text(given, "start"))?, day(text(given, "end"))?);
    told(open(given).and_then(|read| agg::view(&read, start, end, now)))
}

/// グラフの画面。`parts` にあるものだけ: `dashboard` `history` `today`
pub fn graph(given: &J, now: NaiveDateTime) -> Done<J> {
    let (start, end) = (day(text(given, "start"))?, day(text(given, "end"))?);
    let (date, target) = (text(given, "report_date"), given["target"].as_f64());
    let each = || -> Seen<J> {
        let read = open(given)?;
        let mut out = json!({});
        for part in given["parts"].as_array().into_iter().flatten().filter_map(J::as_str) {
            out[part] = match part {
                "dashboard" => dashboard::view(&read, date, start, end, given["mode"] == "period", target, now)?,
                "history" => dashboard::history(&read, start, end, target)?,
                "today" => dashboard::today(&read, date)?,
                _ => return Err(format!("知らない部分です: {part}").into()),
            };
        }
        Ok(out)
    };
    told(each())
}

/// 内訳番号99 の表。`lines` は読むラインと、その場所
pub fn code99(given: &J, now: NaiveDateTime) -> Done<J> {
    let (end, today) = (day(text(given, "end"))?, text(given, "today").parse().map_err(|_| "今日の日付がありません".to_string())?);
    let start = Some(text(given, "start")).filter(|s| !s.is_empty()).map(day).transpose()?;
    let (mut found, mut unread) = (Vec::new(), Vec::new());
    for one in given["lines"].as_array().into_iter().flatten() {
        let (line, shown) = (text(one, "line"), text(one, "shown"));
        if one["copied"] == true && !any_there(&one["places"])? {
            unread.push(format!("{} の控えがありません: {shown}", line_names::label(line, "")));
            continue;
        }
        found.push(code99::read(&Reading::open(one, line)?, end)?);
    }
    Ok(json!({"view": code99::view(&found, text(given, "line"), start, end, today, &json!(unread), now)?}))
}

/// 候補のどれかに、ファイルがあるか。**確かめられないときは、無いとは言わない**
pub fn any_there(places: &J) -> Done<bool> {
    for place in places.as_array().into_iter().flatten().filter_map(J::as_str) {
        if connection::file_state(place.as_ref()).map_err(|e| e.to_string())? {
            return Ok(true);
        }
    }
    Ok(false)
}
