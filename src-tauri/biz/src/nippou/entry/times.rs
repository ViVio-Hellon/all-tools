//! 作業時間(元: `logic/work_time.py`)

use std::collections::BTreeMap;

use super::dec::Dec;
use super::{get, number, trim, Fields, DAY, STOPS};
use crate::nippou::shift::parse_hhmm;

pub const MARKS: [&str; 5] = ["①", "②", "③", "④", "⑤"];
const PARTS: [(&str, &str, f64); 4] = [("KZ", "開始時間（時）", 23.0), ("KH", "開始時間（分）", 59.0), ("SZ", "終了時間（時）", 23.0), ("SH", "終了時間（分）", 59.0)];

/// 直すところ
#[derive(Clone, Debug)]
pub struct Problem {
    pub row: i64,
    pub reason: &'static str,
    pub message: String,
    pub field: &'static str,
}

/// 「時:分」→ 0時からの分
pub fn hhmm(text: &str) -> Option<i64> {
    use chrono::Timelike;
    parse_hhmm(text).map(|t| i64::from(t.hour() * 60 + t.minute()))
}

/// そろえた「07:00」。読めなければ空
pub fn normal(text: &str) -> String {
    hhmm(text).map(|m| format!("{:02}:{:02}", m / 60, m % 60)).unwrap_or_default()
}

fn range_problem(row: i64, values: &Fields) -> Option<Problem> {
    PARTS.iter().find_map(|(name, label, limit)| {
        let text = trim(values, name);
        if text.is_empty() {
            return None;
        }
        let tail = match number(text) {
            Some(v) if (0.0..=*limit).contains(&v) => return None,
            Some(_) if *limit == 59.0 => "（0～59で入力してください）",
            _ => "",
        };
        Some(Problem { row, reason: "time_range", message: format!("{row}行目：{label}の入力が正しくありません。{tail}"), field: name })
    })
}

fn whole(text: &str) -> i64 {
    number(text).unwrap_or(0.0) as i64
}

/// 開始から終了まで。日をまたいだら足す
pub fn elapsed(parts: [&str; 4]) -> i64 {
    let [kz, kh, sz, sh] = parts.map(whole);
    let minutes = sz * 60 + sh - (kz * 60 + kh);
    if minutes < 0 { minutes + DAY } else { minutes }
}

/// 開始と終了が全部打ってあれば、その間
fn span(values: &Fields) -> Option<i64> {
    let parts = PARTS.map(|(name, ..)| trim(values, name));
    parts.iter().all(|p| !p.is_empty()).then(|| elapsed(parts))
}

/// 停止の分。読めなければ 0
pub fn stop_minutes(text: &str) -> Dec {
    number(text).and_then(Dec::of).unwrap_or(Dec::from(0))
}

pub fn stop_total(values: &Fields) -> Dec {
    STOPS.iter().map(|(_, m)| stop_minutes(get(values, m))).collect::<Vec<_>>().iter().sum()
}

/// 直の長さ
pub fn shift_minutes(start: &str, end: &str) -> i64 {
    match (hhmm(start), hhmm(end)) {
        (Some(s), Some(e)) => if e > s { e - s } else { e - s + DAY },
        _ => 0,
    }
}

/// 1行の作業時間の上限(その直の長さ)。管理者は、1〜3直のいちばん長いもの
pub fn shift_limit(times: &[(String, String, String)], current: &str, admin: bool) -> i64 {
    let lengths: Vec<(&str, i64)> = times.iter().map(|(k, s, e)| (k.as_str(), shift_minutes(s, e))).collect();
    if admin {
        return lengths.iter().filter(|(k, v)| ["1", "2", "3"].contains(k) && *v > 0).map(|l| l.1).max().unwrap_or(0);
    }
    if let Some((_, v)) = lengths.iter().find(|(k, _)| !k.is_empty() && current.contains(k)) {
        return *v;
    }
    if current.contains("日勤") || current.contains('昼') { lengths.iter().find(|(k, _)| *k == "昼").map_or(0, |l| l.1) } else { 0 }
}

fn over(row: i64, limit: i64) -> Problem {
    Problem { row, reason: "over_shift", message: format!("{row}行目の時間入力が正しくありません。作業時間が直の規定時間（{limit}分）を超えています。"), field: "" }
}

fn same(row: i64) -> Problem {
    Problem { row, reason: "same_time", message: format!("{row}行目の時間入力が正しくありません。開始時間と終了時間が同じになっています。"), field: "" }
}

fn negative(row: i64) -> Problem {
    Problem { row, reason: "negative_time", message: format!("{row}行目：作業時間がマイナスです。停止時間が作業時間を超えていないか確かめてください。"), field: "" }
}

fn has_stop(values: &Fields) -> bool {
    STOPS.iter().any(|(_, m)| !trim(values, m).is_empty())
}

/// 行ごとの作業時間(停止を引いた分)。直すところがあれば、最初の1つだけ
pub fn compute(rows: &BTreeMap<i64, Fields>, limit: i64) -> Result<BTreeMap<i64, String>, Problem> {
    if let Some(p) = rows.iter().find_map(|(row, values)| range_problem(*row, values)) {
        return Err(p);
    }
    let mut times = BTreeMap::new();
    for (row, values) in rows {
        let Some(minutes) = span(values) else { continue };
        if limit != 0 && minutes > limit {
            return Err(over(*row, limit));
        }
        if minutes == 0 {
            return Err(same(*row));
        }
        times.insert(*row, Dec::from(minutes));
    }
    for (row, values) in rows.iter().filter(|(_, v)| has_stop(v)) {
        let left = times.get(row).unwrap_or(&Dec::from(0)) - &stop_total(values);
        if left.negative() {
            if times.contains_key(row) {
                return Err(negative(*row));
            }
            continue;
        }
        times.insert(*row, left);
    }
    Ok(times.into_iter().map(|(row, m)| (row, m.plain().fixed())).collect())
}

/// 行ごとの、直すところ(1行に1つ)
pub fn problems(rows: &BTreeMap<i64, Fields>, limit: i64) -> Vec<Problem> {
    rows.iter().filter_map(|(row, values)| {
        if let Some(p) = range_problem(*row, values) {
            return Some(p);
        }
        if let Some(minutes) = span(values) {
            if limit != 0 && minutes > limit {
                return Some(over(*row, limit));
            }
            if minutes == 0 {
                return Some(same(*row));
            }
            if has_stop(values) && (&Dec::from(minutes) - &stop_total(values)).negative() {
                return Some(negative(*row));
            }
        }
        stop_pair(*row, values)
    }).collect()
}

/// 停止の記号と分の、片方だけ
fn stop_pair(row: i64, values: &Fields) -> Option<Problem> {
    STOPS.iter().zip(MARKS).find_map(|((code_field, time_field), mark)| {
        let (code, raw) = (trim(values, code_field), trim(values, time_field));
        let timed = stop_minutes(raw).positive();
        let (message, field) = match (code.is_empty(), timed) {
            (false, false) => (format!("{row}行目：作業停止{mark}「{code}」の時間が入っていません。時間(分)を打ってください(停止でなければ記号を消す)。"), *time_field),
            (true, true) => (format!("{row}行目：作業停止{mark}の時間({raw}分)に記号がありません。記号を選んでください(停止でなければ時間を消す)。"), *code_field),
            _ => return None,
        };
        Some(Problem { row, reason: "stop_pair", message, field })
    })
}

/// 打刻の分を5分刻みに(1〜4 は下、6〜9 は上)
pub fn stamp(hour: u32, minute: u32) -> (String, String) {
    let (tens, ones) = (minute - minute % 10, minute % 10);
    let minute = match ones {
        0 | 5 => minute,
        1..=4 => tens,
        _ => tens + 10,
    };
    let (hour, minute) = if minute >= 60 { ((hour + 1) % 24, minute - 60) } else { (hour, minute) };
    (format!("{hour:02}"), format!("{minute:02}"))
}
