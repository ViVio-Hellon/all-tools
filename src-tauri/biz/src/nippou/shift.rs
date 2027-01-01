//! 直の時刻(元: `logic/shift.py` `logic/shift_rows.py` の、終わりの時刻を決める所)

use chrono::{Days, NaiveDate, NaiveDateTime, NaiveTime};

use crate::line_names;
use crate::pynum::{digit, is_space, strip};
use crate::pystr::nfkc;

/// 基本の直: マスタの鍵・名前・控えの始まりと終わり
pub const BASE: [(&str, &str, &str, &str); 4] = [("1", "1直", "07:00", "15:00"), ("2", "2直", "15:00", "22:50"), ("3", "3直", "22:50", "07:00"), ("昼", "日勤", "07:00", "17:00")];

/// 手元の時間用の1行
pub struct ShiftRow {
    pub key: String,
    pub start: String,
    pub end: String,
    /// 使うライン。空なら全ライン
    pub lines: Vec<String>,
    /// 早出・残業の分
    pub early: i64,
    pub overtime: i64,
}

impl ShiftRow {
    pub fn new(key: &str, start: &str, end: &str, lines: &str) -> Self {
        Self { key: key.split('@').next().unwrap_or("").into(), start: start.into(), end: end.into(), lines: parse_lines(lines), early: 0, overtime: 0 }
    }
    /// 手元に置く鍵(`鍵@ライン`)
    pub fn stored_key(&self) -> String {
        if self.lines.is_empty() { self.key.clone() } else { format!("{}@{}", self.key, self.lines.join("、")) }
    }
}

/// ラインの書き方を正規の呼び名へ
pub fn line_code(text: &str) -> String {
    let value = line_names::same(text);
    match line_names::read(&value).code {
        "" => line_names::upgrade(&value),
        code => code.into(),
    }
}

fn parse_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in strip(&nfkc(text)).split(|c| is_space(c) || matches!(c, '、' | ',' | '，' | '/' | '／')) {
        let name = line_code(part);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// 「7:00」「07:00:00」→ 時刻。読めなければ `None`
pub fn parse_hhmm(text: &str) -> Option<NaiveTime> {
    let text = nfkc(text);
    let parts: Vec<&str> = strip(&text).split(':').collect();
    let number = |t: &str, widths: &[usize]| -> Option<u32> {
        let found: Option<Vec<u32>> = t.chars().map(|c| digit(c).map(u32::from)).collect();
        found.filter(|d| widths.contains(&d.len())).map(|d| d.iter().fold(0, |sum, n| sum * 10 + n))
    };
    let (hour, minute) = match parts.as_slice() {
        [h, m] => (number(h, &[1, 2])?, number(m, &[2])?),
        [h, m, s] => {
            number(s, &[2])?;
            (number(h, &[1, 2])?, number(m, &[2])?)
        }
        _ => return None,
    };
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// そのラインで使う行。鍵の順は、先に出た順
pub fn chosen<'a>(rows: &'a [ShiftRow], line: &str) -> Vec<(&'a str, &'a ShiftRow)> {
    let line = line_code(line);
    let mut raw: Vec<(&'a str, &'a ShiftRow)> = Vec::new();
    for own in [false, true] {
        for row in rows.iter().filter(|r| r.lines.is_empty() != own && (!own || r.lines.contains(&line))) {
            match raw.iter_mut().find(|(k, _)| *k == row.key) {
                Some(old) => old.1 = row,
                None => raw.push((row.key.as_str(), row)),
            }
        }
    }
    raw
}

/// 直の名前 → 始まりと終わり
pub struct Times(Vec<(String, NaiveTime, NaiveTime)>);

impl Times {
    /// そのラインで使う直。ラインを決めた行が、全ラインの行に勝つ
    pub fn of(rows: &[ShiftRow], line: &str) -> Self {
        let raw = chosen(rows, line);
        let pair = |row: &ShiftRow| Some((parse_hhmm(&row.start)?, parse_hhmm(&row.end)?));
        let mut out: Vec<(String, NaiveTime, NaiveTime)> = Vec::new();
        for (key, name, start, end) in BASE {
            let found = raw.iter().find(|(k, _)| *k == key).and_then(|(_, r)| pair(r)).or_else(|| Some((parse_hhmm(start)?, parse_hhmm(end)?)));
            out.extend(found.map(|(s, e)| (name.to_string(), s, e)));
        }
        for (key, row) in raw.iter().filter(|(k, _)| BASE.iter().all(|b| b.0 != *k)) {
            let Some((start, end)) = pair(row) else { continue };
            let name = shift_name(key);
            if out.iter().all(|(n, ..)| *n != name) {
                out.push((name, start, end));
            }
        }
        Self(out)
    }

    /// その日のその直の終わり。知らない直は `None`
    pub fn end_at(&self, shift: &str, day: NaiveDate) -> Option<NaiveDateTime> {
        let (_, start, end) = self.0.iter().find(|(n, ..)| n == shift)?;
        let day = if end <= start { day.checked_add_days(Days::new(1))? } else { day };
        Some(day.and_time(*end))
    }
}

/// マスタの鍵 → 直の名前
pub fn shift_name(key: &str) -> String {
    let text = line_names::same(key);
    match BASE.iter().find(|b| b.0 == text) {
        Some(b) => b.1.into(),
        None if text.is_empty() || text.ends_with('直') => text,
        None => format!("{text}直"),
    }
}
