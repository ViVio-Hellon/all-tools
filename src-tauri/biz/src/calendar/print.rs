//! 印刷用の1枚(元: `calendar_app/printing.py`)。決まった部分(`print.html`)は Python の出力から取ったもの

use std::collections::HashMap;

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, Weekday};

use super::holiday::holiday_name;
use super::records::{day_text, DayRecord, DATE_KEY};
use super::view_rights::Rights;

pub const CELLS: u64 = 42;
const YEARS: (i64, i64) = (2000, 2100);

/// 表示できる年月に収める。端を越えたら端の月で止める
pub fn clamp(year: i64, month: i64) -> (i32, u32) {
    let (year, month) = match month {
        ..1 => (year.saturating_sub(1), 12),
        1..=12 => (year, month),
        _ => (year.saturating_add(1), 1),
    };
    if year > YEARS.1 {
        (YEARS.1 as i32, 12)
    } else if year < YEARS.0 {
        (YEARS.0 as i32, 1)
    } else {
        (year as i32, month as u32)
    }
}

/// カレンダーの左上の日(1日を含む週の日曜)
pub fn grid_start(year: i32, month: u32) -> NaiveDate {
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("収めた年月");
    first - Days::new(first.weekday().num_days_from_sunday().into())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

pub struct Sheet<'a> {
    pub year: i32,
    pub month: u32,
    pub records: &'a HashMap<String, Vec<DayRecord>>,
    pub my_line: &'a str,
    pub rights: &'a Rights,
    pub now: NaiveDateTime,
    pub version: &'a str,
}

impl Sheet<'_> {
    pub fn html(&self) -> String {
        let start = grid_start(self.year, self.month);
        let days: Vec<String> = (0..CELLS).map(|i| self.cell(start + Days::new(i))).collect();
        let rows: Vec<String> = days.chunks(7).map(|week| format!("    <tr>{}</tr>", week.concat())).collect();
        let line = if self.my_line.is_empty() { String::new() } else { format!("　ライン設定: {}", escape(self.my_line)) };
        // 入れた中身を、もう一度置き換えないように、前から1つずつ入れる
        let mut out = String::new();
        let mut rest = include_str!("print.html");
        while let Some((before, name, after)) = rest.split_once('@').and_then(|(b, r)| r.split_once('@').map(|(n, a)| (b, n, a))) {
            out += before;
            match name {
                "YEAR" => out += &self.year.to_string(),
                "MONTH" => out += &self.month.to_string(),
                "ROWS" => out += &rows.join("\n"),
                "NOW" => out += &self.now.format("%Y/%m/%d %H:%M:%S").to_string(),
                "LINE" => out += &line,
                "VERSION" => out += &escape(self.version),
                // 差し込む所ではない(CSS の `@page` など)
                _ => {
                    out.push('@');
                    rest = &rest[before.len() + 1..];
                    continue;
                }
            }
            rest = after;
        }
        out + rest
    }

    fn cell(&self, day: NaiveDate) -> String {
        if day.month() != self.month {
            return "<td class=\"out\"></td>".into(); // 前後の月は日付も出さない
        }
        let holiday = holiday_name(day);
        let class = match day.weekday() {
            _ if !holiday.is_empty() => " class=\"holiday\"",
            Weekday::Sun => " class=\"holiday\"",
            Weekday::Sat => " class=\"sat\"",
            _ => "",
        };
        let mut inner = format!("<span class=\"daynum\">{}</span>", day.day());
        if !holiday.is_empty() {
            inner += &format!("<span class=\"holiday-name\">{holiday}</span>");
        }
        let found = self.records.get(&day.format(DATE_KEY).to_string()).map_or(&[][..], Vec::as_slice);
        let text = day_text(found, self.my_line, self.rights);
        if !text.is_empty() {
            inner += &format!("<div class=\"body\">{}</div>", escape(&text));
        }
        format!("<td{class}>{inner}</td>")
    }
}
