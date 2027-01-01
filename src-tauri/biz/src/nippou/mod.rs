//! 日報(元: `tools/nippou/nippou/`)
//!
//! 手元DB に書くのは、ここだけ(`hand.rs` `month.rs`)。表を用意するのと、読むのは、まだ日報(Python)もする

mod agg;
mod agg_doors;
mod calc_doors;
mod backup;
pub mod close;
mod code99;
pub mod conf;
mod daily;
pub mod desk;
mod dashboard;
mod diary;
mod doors;
pub mod entry;
mod entry_doors;
mod files;
mod formula;
pub mod front;
mod graph_doors;
mod gw;
mod hand;
pub mod line_view;
mod lots;
mod master;
mod master_doors;
pub mod masters;
pub mod month;
mod operator;
mod paper;
pub mod push;
pub mod progress;
mod push_doors;
mod accdb_copy;
mod import_doors;
mod line_rename;
mod reshift;
mod take;
mod push_log;
mod records_doors;
mod reflection;
mod removal;
mod rest;
pub mod rights;
mod running;
pub mod send;
mod shared_reports;
mod shift;
mod settings_doors;
mod settings_view;
pub mod shift_times;
mod small_doors;
pub mod sounds;
mod standard;
mod standard_guide;
mod standard_push;
mod standard_view;
pub mod store;
mod storage;
mod summary;
pub mod tabs;
pub mod test_mode;
mod vc;
mod view;
pub mod work;
mod work_doors;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use crate::source_db::Copier;

/// Python から頼まれる仕事。`now` は、その PC のいまの時刻
pub fn ask(what: &str, given: &J, now: NaiveDateTime) -> Result<J, String> {
    match what {
        "month_check" => month::check_for(given, now),
        "month_plan" => month::plan(given, now),
        "month_run" => month::run_for(given, now, &|_, _, _| Ok(())),
        "hand" => hand::answer(given, now),
        "backup_flush" => backup::flush(given, now),
        "backup_pull" => backup::pull(given, now),
        "backup_import" => backup::import(given, now),
        "check" | "factor" | "entry" => entry::ask(what, given, now),
        "csv_day" => daily::answer(given),
        "agg" => view::agg(given, now),
        "graph" => view::graph(given, now),
        "code99" => view::code99(given, now),
        "standard" => standard_view::standard(given),
        "works" => standard_view::works(given),
        "power" => standard_view::power(given),
        "standard_guide" => standard_guide::view(),
        "lots" => lots::search(given, now),
        "push_log" => push_log::view(given),
        "push" => push::answer(given, now),
        "paper" => paper::answer(given),
        "vc" => vc::answer(given, now),
        "gw" => gw::answer(given, now),
        _ => Err(format!("知らない仕事です: {what}")),
    }
}

/// 渡された設定の字。無ければ空
fn text<'a>(given: &'a J, name: &str) -> &'a str {
    given[name].as_str().unwrap_or("")
}

/// 渡された場所の並び
fn paths(list: &J) -> Vec<PathBuf> {
    list.as_array().into_iter().flatten().filter_map(J::as_str).map(PathBuf::from).collect()
}

/// 参照用マスタを手元へ写す人。写しの置き場所ごとに1つ(写したことを覚えておく)
fn copier(dir: &Path) -> Arc<Copier> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, Arc<Copier>>>> = Mutex::new(None);
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().entry(dir.into()).or_insert_with(|| Arc::new(Copier::new(dir))).clone()
}

/// 思わぬ失敗ではなく、画面に出す断り
fn refused(why: String) -> J {
    json!({"failed": why})
}
