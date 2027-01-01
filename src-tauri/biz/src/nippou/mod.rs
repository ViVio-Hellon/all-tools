//! 日報(元: `tools/nippou/nippou/`)
//!
//! 手元DB は、まだ日報(Python)と分け合っている。ここが書くのは、`month.rs` の「月の書き出しを済ませた」覚えだけ

mod agg;
mod code99;
mod dashboard;
mod formula;
mod lots;
pub mod month;
mod operator;
mod push_log;
mod shared_reports;
mod shift;
mod standard;
mod standard_guide;
mod standard_view;
pub mod store;
mod summary;
mod view;

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

/// Python から頼まれる仕事。`now` は、その PC のいまの時刻
pub fn ask(what: &str, given: &J, now: NaiveDateTime) -> Result<J, String> {
    match what {
        "month_check" => month::check_for(given, now),
        "month_plan" => month::plan(given, now),
        "month_run" => month::run_for(given, now),
        "agg" => view::agg(given, now),
        "graph" => view::graph(given, now),
        "code99" => view::code99(given, now),
        "standard" => standard_view::standard(given),
        "works" => standard_view::works(given),
        "power" => standard_view::power(given),
        "standard_guide" => standard_guide::view(),
        "lots" => lots::search(given, now),
        "push_log" => push_log::view(given),
        _ => Err(format!("知らない仕事です: {what}")),
    }
}

/// 渡された設定の字。無ければ空
fn text<'a>(given: &'a J, name: &str) -> &'a str {
    given[name].as_str().unwrap_or("")
}

/// 思わぬ失敗ではなく、画面に出す断り
fn refused(why: String) -> J {
    json!({"failed": why})
}
