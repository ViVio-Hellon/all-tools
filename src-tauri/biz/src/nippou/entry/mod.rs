//! 日報入力(元: `app/routes/entry.py` と、それが使う `logic/`)

pub mod around;
pub mod checks;
pub mod clock;
pub mod dec;
pub mod factor;
pub mod fill;
pub mod grid;
pub mod screen;
pub mod split;
pub mod spread;
pub mod times;

use std::collections::HashMap;

use chrono::NaiveDateTime;
use serde_json::Value as J;

use super::store::{Done, Store};
use super::{push, summary};
use crate::pynum::{py_float, strip};

/// 1行の欄。`LOT` `KZ` … → 打った字
pub type Fields = HashMap<String, String>;

/// 停止の記号と分の欄の組
pub const STOPS: [(&str, &str); 5] = [("S", "TH"), ("SS", "THS"), ("STH", "THT"), ("S4", "TH4"), ("S5", "TH5")];
pub const DAY: i64 = 24 * 60;

pub fn get<'a>(row: &'a Fields, name: &str) -> &'a str {
    row.get(name).map_or("", String::as_str)
}

/// 前後の空きを除いた字
pub fn trim<'a>(row: &'a Fields, name: &str) -> &'a str {
    strip(get(row, name))
}

/// 数として読めるもの(読めないとき `None`)
pub fn number(text: &str) -> Option<f64> {
    py_float(strip(text))
}

pub fn fields(given: &J) -> Fields {
    given.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").into())).collect()
}

/// 直を確かめる・係数を数え直す
pub fn ask(what: &str, given: &J, now: NaiveDateTime) -> Done<J> {
    let store = Store::open(summary::first_file(&given["places"]))?;
    if what == "entry" {
        return screen::Screen::new(&store, given, now)?.run(super::text(given, "act"));
    }
    let keys = push::shift_keys(&given["keys"]);
    let key = keys.first().ok_or("直が決まっていません")?;
    match what {
        "check" => checks::answer(&store, key, given),
        _ => factor::answer(&store, key, given, now),
    }
}
