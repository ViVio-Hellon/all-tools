//! 設定画面から頼まれる仕事のうち、共有のファイルを読み書きするもの(マスタ管理・アクセス権限の表・表の入れ替え)。
//!
//! 管理者パスワードは、頼む側(Python)が確かめてある

use std::path::Path;

use serde_json::{json, Map, Value as J};

use super::access::{ensure_table, path_problem, Identity};
use super::lines::TABLE_PREFIX;
use super::master::Place;
use super::refresh;
use super::shared::SharedDb;
use super::text;
use crate::pyjson::py_str;

/// `given` の `path` が、見る・直すファイル。`unsent(ライン, 管理番号)` は、この端末にまだ送っていない操作があるか
pub fn ask(what: &str, given: &J, base: &SharedDb, unsent: impl Fn(&str, &str) -> Result<bool, String>) -> Result<J, String> {
    let db = SharedDb { path: text(given, "path"), copies: Default::default(), ..base.clone() };
    let me = Identity { login: text(given, "login"), pc: text(given, "pc") };
    // 表を開くときだけは、接続先を決めていないことを言わない(いまの Python のまま)
    let place = Place { db: &db, access: given["access"] == true, configured: what == "open" || given["configured"] != false, me: &me };
    let (table, file) = (text(given, "table"), text(given, "file"));
    let row = &given["row_key"];
    let edit = match what {
        "frame" => return place.frame(),
        "entry" => return place.access_entry(),
        "open" => {
            // 開くたびに写し直す(共有フォルダは、大きさと更新時刻を数秒のあいだ覚えて返す)
            db.forget();
            return place.open(&table, given["page"].as_i64().unwrap_or(0), &text(given, "sort"), &text(given, "dir"));
        }
        "table" => return ensure_table(&db).map(|(ok, text)| json!([ok, text])),
        "problem" => return Ok(path_problem(&db.path).unwrap_or_default().into()),
        "plan" => return refresh::plan(&file, &db),
        "refresh" => {
            if let Some(why) = refresh::stale(&given["seen"], &file) {
                return Ok(json!({"stale": why}));
            }
            let tables: Vec<String> = given["tables"].as_array().into_iter().flatten().map(py_str).collect();
            return refresh::refresh(&file, &db, &tables, Path::new(&text(given, "backup"))).map(|r| r.json());
        }
        "update" => place.update(&table, row, &text(given, "column"), &given["value"], given.get("key"), given.get("before")),
        "insert" => place.insert(&table, given["values"].as_object().unwrap_or(&Map::new())),
        "delete" => place.delete(&table, row, given.get("key"), |number| match table.strip_prefix(TABLE_PREFIX) {
            Some(line) if !place.access => unsent(line, number),
            _ => Ok(false),
        }),
        _ => return Err(format!("知らない仕事です: {what}")),
    };
    Ok(edit?.json())
}
