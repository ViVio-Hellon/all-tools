//! 業者に注文できない日(土曜・日曜・祝日)の案内(元: `kanban/closed_day.py`)。発注は止めない。
//! 祝日の計算はカレンダーと同じ

use chrono::{Datelike, NaiveDate};

use crate::calendar::holiday::holiday_name;

/// その日の案内の文。ふつうの日は空
pub fn notice(day: NaiveDate) -> String {
    let what = match (holiday_name(day), day.weekday().num_days_from_monday()) {
        (name @ ("振替休日" | "国民の休日"), _) => name.into(),
        ("", 5) => "土曜日".into(),
        ("", 6) => "日曜日".into(),
        ("", _) => return String::new(),
        (name, _) => format!("祝日({name})"),
    };
    format!("今日は{what}です。業者に注文できない日です。")
}
