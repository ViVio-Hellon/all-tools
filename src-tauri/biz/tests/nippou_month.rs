//! 日報の月ごとの書き出しが、Python と同じ判断・同じ中身・同じ覚えになるか
#![allow(non_snake_case)]
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use alltools_biz::{log, nippou};
use chrono::NaiveDateTime;
use common::*;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

fn plant_shared(there: &J, root: &Path) {
    let folder = root.join("共有");
    for name in ["日報データ.sqlite3", "日報データ.accdb"] {
        let _ = std::fs::remove_file(folder.join(name));
    }
    let (kind, path) = (s(&there["kind"]), s(&there["path"]).replace("<場所>", &root.display().to_string()));
    match kind {
        "無い" | "フォルダ無し" => {}
        "ある" => {
            std::fs::create_dir_all(&folder).unwrap();
            // 表が1つも無ければ、Python の側も大きさ 0 のファイルになる
            make_db(Path::new(&path), &there["made"]);
        }
        _ => {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(path, if kind == "空" { vec![] } else { vec![b'x'; 200] }).unwrap();
        }
    }
}

fn files(root: &Path) -> J {
    let full = std::env::var_os("GOLDEN_FULL").is_some();
    let mut out = std::collections::BTreeMap::new();
    for top in ["月", "二", "三"] {
        let mut dirs = vec![root.join(top)];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                let body = std::fs::read(&p).unwrap();
                let shown = if full { String::from_utf8(body).unwrap() } else { hex(&Sha256::digest(&body)[..8]) };
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), shown);
            }
        }
    }
    json!(out)
}

#[test]
fn 月の書き出しが全件同じ() {
    let g = golden("日2_月.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("month");
        let root = &temp.0;
        std::fs::write(root.join("ファイル"), "x").unwrap();
        let local = root.join("手元.db");
        let conn = Connection::open(&local).unwrap();
        for sql in list(&g["schema"]) {
            conn.execute_batch(s(sql)).unwrap();
        }
        for (name, t) in scene["start"].as_object().unwrap() {
            let marks = vec!["?"; list(&t[0]).len()].join(",");
            for row in list(&t[1]) {
                conn.execute(&format!("INSERT INTO {name} VALUES ({marks})"), params_from_iter(list(row).iter().map(value))).unwrap();
            }
        }
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            for st in list(&step["edit"]) {
                conn.execute(s(&st[0]), params_from_iter(list(st)[1..].iter().map(value))).unwrap();
            }
            plant_shared(&step["there"], root);
            let now: NaiveDateTime = s(&step["now"]).parse().unwrap();
            let mut given: J = serde_json::from_str(&step["given"].to_string().replace("<場所>", json!(root.display().to_string()).to_string().trim_matches('"'))).unwrap();
            given["places"] = json!([root.join("無い.db"), local]);
            let at = |what: &str| format!("場面{n} {i} {what} {}", step["given"]);
            let said: Arc<Mutex<Vec<J>>> = Arc::default();
            let keep = said.clone();
            let (check, plan, told) = log::with(Arc::new(move |name, level, text| {
                // わけは OS で言い方が変わるので、そこから先は見ない
                let text = text.split_once("書けませんでした: ").map_or(text, |_| text.split_once("書けませんでした: ").unwrap().0);
                keep.lock().unwrap().push(json!([name, level.name(), text]));
            }), || (nippou::ask("month_check", &given, now), nippou::ask("month_plan", &given, now), nippou::ask("month_run", &given, now)));
            let mut told = told.unwrap();
            if told.get("failed").is_some() {
                told = json!({"failed": true});
            }
            for copy in told.pointer_mut("/second/copies").and_then(J::as_array_mut).into_iter().flatten() {
                copy["error"] = json!(copy["error"] != "");
            }
            d.same(|| at("月替わりか"), &step["check"], &check.unwrap());
            d.same(|| at("書き出すライン"), &step["ready"], &plan.unwrap()["lines"]);
            d.same(|| at("答え"), &step["told"], &no_place(&told, root));
            d.same(|| at("記録"), &step["said"], &no_place(&json!(*said.lock().unwrap()), root));
            d.same(|| at("ファイル"), &step["files"], &files(root));
            let mut rolled = conn.prepare("SELECT year, month, done_at, fingerprint FROM month_rollover ORDER BY year, month").unwrap();
            let rolled: Vec<J> = rolled.query_map([], |r| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?]))).unwrap().map(Result::unwrap).collect();
            d.same(|| at("済んだ月"), &step["rolled"], &json!(rolled));
        }
    }
    d.end("日2 月ごとの書き出し");
}
