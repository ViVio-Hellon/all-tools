//! いまの直と報告日(元: `logic/shift.py` `logic/shift_rows.py`)

use chrono::{Days, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};

use crate::nippou::shift::{chosen, parse_hhmm, shift_name, ShiftRow, BASE};
use crate::pynum::digit;

pub const DAY_SHIFT: &str = "日勤";
/// 日勤の残業の終わり
pub const OVERTIME_ENDS: [&str; 2] = ["18:00", "19:00"];

/// 4直・5直など、基本に無い直
#[derive(Clone, Debug)]
pub struct Extra {
    pub name: String,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub early: i64,
    pub overtime: i64,
}

/// 直を決める
#[derive(Clone, Debug)]
pub struct Clock {
    /// 1直・2直・3直・日勤
    base: [(NaiveTime, NaiveTime); 4],
    pub extras: Vec<Extra>,
    /// 作業者が選んだ直
    pin: Option<(NaiveDate, String)>,
}

/// いま選べる直
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub day: NaiveDate,
    pub shift: String,
    pub note: &'static str,
}

impl Candidate {
    pub fn label(&self) -> String {
        if self.note.is_empty() { self.shift.clone() } else { format!("{}({})", self.shift, self.note) }
    }
}

pub fn order(name: &str) -> (i64, String) {
    let digits: Vec<i64> = name.chars().filter_map(digit).map(i64::from).collect();
    (if digits.is_empty() { 999 } else { digits.iter().fold(0, |sum, d| sum * 10 + d) }, name.into())
}

/// 経った分(切り捨て)
pub fn minutes_between(from: NaiveDateTime, to: NaiveDateTime) -> i64 {
    (to - from).num_microseconds().unwrap_or(0).div_euclid(60_000_000)
}

pub fn back(day: NaiveDate, n: u64) -> NaiveDate {
    day.checked_sub_days(Days::new(n)).unwrap_or(day)
}

pub fn ahead(day: NaiveDate, n: u64) -> NaiveDate {
    day.checked_add_days(Days::new(n)).unwrap_or(day)
}

/// `2026年8月1日`
pub fn date_text(day: NaiveDate) -> String {
    day.format("%Y年%-m月%-d日").to_string()
}

impl Clock {
    pub fn for_line(rows: &[ShiftRow], line: &str) -> Self {
        let raw = chosen(rows, line);
        let pair = |r: &ShiftRow| Some((parse_hhmm(&r.start)?, parse_hhmm(&r.end)?));
        let base = BASE.map(|(key, _, start, end)| {
            raw.iter().find(|(k, _)| *k == key).and_then(|(_, r)| pair(r)).unwrap_or_else(|| (parse_hhmm(start).unwrap_or_default(), parse_hhmm(end).unwrap_or_default()))
        });
        let mut extras: Vec<Extra> = raw.iter().filter(|(k, _)| BASE.iter().all(|b| b.0 != *k)).filter_map(|(key, r)| {
            let (start, end) = pair(r)?;
            Some(Extra { name: shift_name(key), start, end, early: r.early, overtime: r.overtime })
        }).collect();
        extras.sort_by_key(|e| order(&e.name));
        Self { base, extras, pin: None }
    }

    /// 選んだ直に固定する(基本の直は固定しない)
    pub fn pinned(&self, day: NaiveDate, shift: &str) -> Self {
        Self { pin: self.extra(shift).map(|_| (day, shift.to_string())), ..self.clone() }
    }

    pub fn extra(&self, shift: &str) -> Option<&Extra> {
        self.extras.iter().find(|e| e.name == shift)
    }

    pub fn bounds(&self, shift: &str) -> Option<(NaiveTime, NaiveTime)> {
        let at = BASE.iter().position(|b| b.1 == shift);
        at.map(|i| self.base[i]).or_else(|| self.extra(shift).map(|e| (e.start, e.end)))
    }

    fn pin_now(&self, now: NaiveDateTime) -> Option<&(NaiveDate, String)> {
        let pin = self.pin.as_ref()?;
        (self.window_start(&pin.1, pin.0)? <= now && now < self.input_close_at(&pin.1, pin.0)?).then_some(pin)
    }

    /// 早出を含めた始まり。基本の直は `None`
    pub fn window_start(&self, shift: &str, day: NaiveDate) -> Option<NaiveDateTime> {
        let e = self.extra(shift)?;
        Some(day.and_time(e.start) - TimeDelta::minutes(e.early.max(0)))
    }

    fn extra_close_at(&self, e: &Extra, day: NaiveDate) -> Option<NaiveDateTime> {
        let end = self.end_at(&e.name, day)?;
        let mut close = end + TimeDelta::minutes(e.overtime.max(0));
        for other in &self.extras {
            for offset in 0..3 {
                let begins = ahead(day, offset).and_time(other.start);
                if end < begins && begins < close {
                    close = begins;
                }
            }
        }
        Some(close)
    }

    /// その日のその直の終わり
    pub fn end_at(&self, shift: &str, day: NaiveDate) -> Option<NaiveDateTime> {
        let (start, end) = self.bounds(shift)?;
        Some(if end <= start { ahead(day, 1) } else { day }.and_time(end))
    }

    /// 打てる終わり(残業を含む)
    pub fn input_close_at(&self, shift: &str, day: NaiveDate) -> Option<NaiveDateTime> {
        if let Some(e) = self.extra(shift) {
            return self.extra_close_at(e, day);
        }
        let end = self.end_at(shift, day)?;
        if shift != DAY_SHIFT {
            return Some(end);
        }
        let start = self.bounds(DAY_SHIFT)?.0;
        Some(OVERTIME_ENDS.iter().filter_map(|t| parse_hhmm(t)).filter(|t| *t > start).map(|t| day.and_time(t)).fold(end, |latest, t| latest.max(t)))
    }

    pub fn candidates(&self, now: NaiveDateTime, day_shift: bool) -> Vec<Candidate> {
        let base = Self { pin: None, ..self.clone() };
        let mut found = vec![Candidate { day: base.today(now, day_shift), shift: base.now(now, day_shift), note: "" }];
        for e in &self.extras {
            for n in [1, 0] {
                let day = back(now.date(), n);
                let (Some(start), Some(close), Some(end)) = (self.window_start(&e.name, day), self.extra_close_at(e, day), self.end_at(&e.name, day)) else { continue };
                if !(start <= now && now < close) {
                    continue;
                }
                let begins = start + TimeDelta::minutes(e.early.max(0));
                found.push(Candidate { day, shift: e.name.clone(), note: if now < begins { "早出" } else if now >= end { "残業" } else { "" } });
            }
        }
        found
    }

    /// 基本の直と、その報告日
    fn base_now(&self, now: NaiveDateTime, day_shift: bool) -> (NaiveDate, &'static str) {
        let (today, t) = (now.date(), now.time());
        let last = NaiveTime::from_hms_opt(23, 59, 0).unwrap_or_default();
        let [(s1, e1), (s2, e2), (s3, e3), _] = self.base;
        if day_shift {
            (today, DAY_SHIFT)
        } else if s1 < t && t < e1 {
            (today, "1直")
        } else if s2 <= t && t < e2 {
            (today, "2直")
        } else if s3 <= t && t <= last {
            (today, "3直")
        } else if t <= e3 {
            (back(today, 1), "3直")
        } else {
            (today, "3直")
        }
    }

    /// いまの直
    pub fn now(&self, now: NaiveDateTime, day_shift: bool) -> String {
        self.pin_now(now).map_or_else(|| self.base_now(now, day_shift).1.into(), |p| p.1.clone())
    }

    /// いまの報告日
    pub fn today(&self, now: NaiveDateTime, day_shift: bool) -> NaiveDate {
        self.pin_now(now).map_or_else(|| self.base_now(now, day_shift).0, |p| p.0)
    }

    /// 直の終わりまでの分。分からなければ -1
    pub fn minutes_left(&self, now: NaiveDateTime, day_shift: bool) -> i64 {
        if let Some((day, shift)) = self.pin_now(now) {
            return self.end_at(shift, *day).map_or(-1, |end| minutes_between(now, end));
        }
        let shift = self.now(now, day_shift);
        let Some((_, end)) = self.bounds(&shift) else { return -1 };
        let day = if shift == "3直" && now.hour() >= 12 { ahead(now.date(), 1) } else { now.date() };
        minutes_between(now, day.and_time(end))
    }

    /// 始まりと終わりの字。知らない直は空
    pub fn bounds_text(&self, shift: &str) -> (String, String) {
        self.bounds(shift).map_or_else(Default::default, |(s, e)| (s.format("%H:%M").to_string(), e.format("%H:%M").to_string()))
    }
}
