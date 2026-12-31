//! 月・日・選べる作業者・宛先・履歴の答え(元: `calendar_app/presenters/calendar.py` `history.py`)

use std::collections::HashMap;

use chrono::{Datelike, Days, NaiveDate};
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::holiday::holiday_name;
use super::print::{clamp, grid_start, CELLS};
use super::records::{day_text, detail, month_records, rows, shift_neighbours, tooltip, DayRecord, DATE_KEY};
use super::store::{day_records, find, line_groups, member_count, workers, Sql, DATA};
use super::view_rights::Rights;
use crate::pynum::{py_int, strip, Value};
use crate::pystr::head;
use crate::pytime::strptime;

const WEEKDAYS: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];

/// 見る人: この端末のラインと、閲覧の決まり
pub struct Eyes<'a> {
    pub line: &'a str,
    pub rights: &'a Rights,
}

impl Eyes<'_> {
    pub fn sees(&self, rec: &DayRecord) -> bool {
        rec.shown(self.line, self.rights)
    }
}

pub fn parse_date(text: &str) -> Option<NaiveDate> {
    strptime(strip(text), DATE_KEY).map(|d| d.date())
}
fn key(day: NaiveDate) -> String {
    day.format(DATE_KEY).to_string()
}
fn weekday(day: NaiveDate) -> usize {
    day.weekday().num_days_from_sunday() as usize
}

pub fn month(conn: &Connection, year: i64, month: i64, today: NaiveDate, eyes: &Eyes) -> Sql<J> {
    let (year, month) = clamp(year, month);
    let start = grid_start(year, month);
    let records = month_records(conn, start, start + Days::new(CELLS - 1))?;
    let cells: Vec<J> = (0..CELLS).map(|i| {
        let day = start + Days::new(i);
        let inside = (day.year(), day.month()) == (year, month);
        let holiday = holiday_name(day);
        let given: &[DayRecord] = if inside { records.get(&key(day)).map_or(&[], Vec::as_slice) } else { &[] };
        let shown: Vec<&DayRecord> = given.iter().filter(|r| eyes.sees(r)).collect();
        let tone = match weekday(day) {
            _ if !inside => "out",
            0 => "holiday",
            _ if !holiday.is_empty() => "holiday",
            6 => "sat",
            _ => "weekday",
        };
        json!({"date": key(day), "day": day.day(), "tone": tone, "in_month": inside, "today": inside && day == today, "holiday": holiday,
               "body": day_text(given, eyes.line, eyes.rights), "tip": tooltip(&shown), "count": shown.len()})
    }).collect();
    let weekdays: Vec<J> = WEEKDAYS.iter().enumerate().map(|(i, n)| json!({"label": n, "tone": match i { 0 => "sun", 6 => "sat", _ => "" }})).collect();
    let notice = if member_count(conn)? > 0 { "" } else { "班員名簿が取り込まれていません。設定画面から取り込んでください。" };
    Ok(json!({"year": year, "month": month, "title": format!("{year}年 {month}月"), "weekdays": weekdays, "cells": cells, "my_line": eyes.line,
              "can_prev": (year, month) > (2000, 1), "can_next": (year, month) < (2100, 12), "notice": notice}))
}

/// 登録の中身の目印。画面で選んだあとに変わっていないかを確かめる
pub fn mark(rec: &DayRecord) -> String {
    [&rec.kubun, &rec.naiyou, &rec.code, &rec.group, &rec.line].map(String::as_str).join("\u{1f}")
}

fn item(rec: &DayRecord) -> J {
    let (caption, meta) = if rec.is_rest() {
        let shift = if rec.shift.is_empty() { String::new() } else { format!(" ({}直)", rec.shift) };
        let group = if rec.group.is_empty() { String::new() } else { format!("{}班", rec.group) };
        let parts: Vec<&str> = [rec.line.as_str(), &group].into_iter().filter(|t| !t.is_empty()).collect();
        (format!("[休み] {}{shift}", rec.naiyou), parts.join(" "))
    } else {
        (format!("[連絡] {}", rec.naiyou), rec.origin_when())
    };
    json!({"id": rec.id, "mark": mark(rec), "caption": caption, "kind": if rec.is_rest() { "rest" } else { "comment" },
           "line": rec.line, "group": rec.group, "meta": meta})
}

pub fn day(conn: &Connection, day: NaiveDate, eyes: &Eyes) -> Sql<J> {
    let mut records = day_records(conn, day)?;
    records.retain(|r| eyes.sees(r));
    let title = format!("{}年{}月{}日 ({})", day.year(), day.month(), day.day(), WEEKDAYS[weekday(day)]);
    Ok(json!({"date": key(day), "title": title, "detail": detail(&records), "items": records.iter().map(item).collect::<Vec<_>>()}))
}

/// 休みを登録できる作業者(ライン → 班 → 人)
pub fn worker_options(conn: &Connection, my_line: &str) -> Sql<J> {
    let found = workers(conn, my_line)?;
    type Groups<'a> = Vec<(&'a str, Vec<J>)>;
    let mut lines: Vec<(&str, Groups)> = Vec::new();
    for w in &found {
        let at = lines.iter().position(|(n, _)| *n == w.line).unwrap_or_else(|| {
            lines.push((&w.line, Vec::new()));
            lines.len() - 1
        });
        let groups = &mut lines[at].1;
        let at = groups.iter().position(|(n, _)| *n == w.group).unwrap_or_else(|| {
            groups.push((&w.group, Vec::new()));
            groups.len() - 1
        });
        groups[at].1.push(json!({"code": w.code, "name": w.name, "group": w.group, "line": w.line, "needs_shift": !w.is_day_shift()}));
    }
    let lines: Vec<J> = lines.into_iter().map(|(line, groups)| {
        let groups: Vec<J> = groups.into_iter().map(|(g, w)| json!({"group": g, "workers": w})).collect();
        json!({"line": line, "groups": groups})
    }).collect();
    let links: Map<String, J> = ["1", "2", "3"].iter().filter_map(|s| {
        let (prev, next) = shift_neighbours(s)?;
        Some((s.to_string(), json!({"overtime": prev.to_string(), "early": next.to_string()})))
    }).collect();
    Ok(json!({"lines": lines, "my_line": my_line, "total": found.len(), "shift_links": links}))
}

/// 連絡の宛先に選べるラインと班
pub fn comment_targets(conn: &Connection, eyes: &Eyes) -> Sql<J> {
    let (mut lines, mut groups) = (Vec::<String>::new(), Map::new());
    for (line, group) in line_groups(conn)? {
        if !eyes.rights.choose && line != eyes.line {
            continue;
        }
        let there = groups.entry(line.clone()).or_insert_with(|| {
            lines.push(line);
            json!([])
        });
        if let Some(list) = there.as_array_mut().filter(|l| !l.contains(&json!(group))) {
            list.push(json!(group));
        }
    }
    Ok(json!({"lines": lines, "groups": groups, "my_line": eyes.line, "can_choose_line": eyes.rights.choose}))
}

// ------------------------------------------------------------------ 履歴
fn index(year: i64, month: i64) -> i64 {
    year * 12 + month - 1
}

/// 履歴で選べる月: 登録がある最も古い月から先月まで
pub struct Choices {
    first: Option<(i64, i64)>,
    last: (i64, i64),
    shown: HashMap<String, i64>,
}

impl Choices {
    /// 月の形が読めない登録があれば None
    pub fn read(conn: &Connection, today: NaiveDate, eyes: &Eyes) -> Sql<Option<Self>> {
        let before = key(today.with_day(1).unwrap_or(today));
        let months = find(conn, &format!("SELECT substr(\"日付\", 1, 7) AS ym FROM \"{DATA}\" WHERE \"日付\" < ? GROUP BY ym"), &[before.as_str().into()])?;
        let first = months.iter().map(|r| r.get("ym")).filter(|v| v.truthy()).map(Value::py_str).min();
        let mut shown = HashMap::new();
        for row in rows(conn, &format!("SELECT * FROM \"{DATA}\" WHERE \"日付\" < ?"), &[&before])? {
            let date = row.get("日付").text_or_empty();
            let ym = head(&date, 7);
            if !ym.is_empty() && eyes.sees(&DayRecord::read(&row)) {
                *shown.entry(ym.to_string()).or_insert(0) += 1;
            }
        }
        let (y, m) = clamp(i64::from(today.year()), i64::from(today.month()) - 1);
        let last = (y.into(), m.into());
        let Some(first) = first else {
            return Ok(Some(Self { first: None, last, shown }));
        };
        let part = |from: usize, to: usize| py_int(&first.chars().skip(from).take(to - from).collect::<String>());
        Ok(part(0, 4).zip(part(5, 7)).map(|f| Self { first: Some(f), last, shown }))
    }

    pub fn has(&self, year: i64, month: i64) -> bool {
        self.first.is_some_and(|f| (index(f.0, f.1)..=index(self.last.0, self.last.1)).contains(&index(year, month)))
    }
    /// 初めに出す月
    pub fn latest(&self) -> Option<(i64, i64)> {
        self.first.map(|_| self.last)
    }

    pub fn to_json(&self) -> J {
        let Some(first) = self.first else {
            return json!({"years": [], "latest": null, "earliest": null, "message": "過去の月の登録がありません。"});
        };
        let years: Vec<J> = (first.0..=self.last.0).map(|year| {
            let count = |m: i64| self.shown.get(&format!("{year:04}/{m:02}")).copied().unwrap_or(0);
            let months: Vec<J> = (1..=12).map(|m| json!({"month": m, "label": format!("{m}月"), "count": count(m), "selectable": self.has(year, m)})).collect();
            json!({"year": year, "months": months, "total": (1..=12).map(count).sum::<i64>()})
        }).collect();
        let at = |(y, m): (i64, i64)| json!({"year": y, "month": m});
        json!({"years": years, "latest": at(self.last), "earliest": at(first), "message": ""})
    }
}

pub fn history_month(conn: &Connection, year: i64, month_no: i64, today: NaiveDate, eyes: &Eyes, listed: &Choices) -> Sql<J> {
    let mut out = month(conn, year, month_no, today, eyes)?;
    let now = index(out["year"].as_i64().unwrap_or(0), out["month"].as_i64().unwrap_or(1));
    let count: i64 = out["cells"].as_array().into_iter().flatten().filter_map(|c| c["count"].as_i64()).sum();
    out["readonly"] = true.into();
    out["can_prev"] = listed.first.is_some_and(|f| now > index(f.0, f.1)).into();
    out["can_next"] = listed.first.is_some_and(|_| now < index(listed.last.0, listed.last.1)).into();
    out["count"] = count.into();
    out["notice"] = "".into();
    Ok(out)
}

pub fn history_day(conn: &Connection, on: NaiveDate, eyes: &Eyes) -> Sql<J> {
    let view = day(conn, on, eyes)?;
    Ok(json!({"date": view["date"], "title": view["title"], "detail": view["detail"], "count": view["items"].as_array().map_or(0, Vec::len)}))
}
