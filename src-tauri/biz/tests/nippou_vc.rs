//! VC長さ計算の答え・記録・マスタの中身・控えが、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use alltools_biz::{log, nippou};
use chrono::NaiveDateTime;
use common::*;
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Value as J};

/// DB の表ぜんぶ(見本と同じ形: 表の名前 → [作る文, 列の数, 行])
fn tables(path: &Path) -> BTreeMap<String, J> {
    let conn = Connection::open(path).unwrap();
    let spaces = regex::Regex::new(r"\s+").unwrap();
    let notes = regex::Regex::new(r"--[^\n]*").unwrap();
    let mut st = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table'").unwrap();
    let names: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    names.into_iter().map(|(name, made)| {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")).unwrap();
        let width = st.column_count();
        let cell = |v: ValueRef<'_>| match v {
            ValueRef::Null => J::Null,
            ValueRef::Integer(i) => json!(i),
            ValueRef::Real(x) => f(x),
            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
            ValueRef::Blob(b) => json!({"b": hex(b)}),
        };
        let rows: Vec<J> = st.query_map([], |r| Ok((0..width).map(|i| cell(r.get_ref(i).unwrap())).collect())).unwrap().map(Result::unwrap).collect();
        let made = spaces.replace_all(&notes.replace_all(&made, ""), " ").into_owned();
        (name, json!([made, width, rows]))
    }).collect()
}

#[test]
fn VC計算が全件同じ() {
    let g = golden("日4_VC.json");
    let mut d = Diff::default();
    let mut edits = 0;
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("vc");
        let root = &temp.0;
        let (folder, away) = (root.join("置き場"), root.join("よけた"));
        let (path, cache) = (folder.join("VC計算マスタ.sqlite3"), root.join("控え").join("snap.json"));
        let kind = s(&scene["kind"]);
        if kind != "フォルダ無し" {
            std::fs::create_dir(&folder).unwrap();
        }
        match kind {
            "壊れた" => std::fs::write(&path, vec![b'x'; 5000]).unwrap(),
            "表が無い" => Connection::open(&path).unwrap().execute_batch("CREATE TABLE a (b); DROP TABLE a").unwrap(),
            "新しい" | "フォルダ無し" => {}
            _ => build_db(&path, &scene["start"]),
        }
        edits += 1;
        let mut kept: BTreeMap<String, J> = BTreeMap::new();
        let mut first = true;
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            if !list(&step["edits"]).is_empty() {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();      // Python の sqlite3 は、つながりを確かめないのが既定
                for sql in list(&step["edits"]) {
                    conn.execute_batch(s(sql)).unwrap();
                }
            }
            if step["fresh"] == true {
                edits += 1;
            }
            match s(&step["moved"]) {
                "よける" => std::fs::rename(&folder, &away).unwrap(),
                "戻す" => std::fs::rename(&away, &folder).unwrap(),
                _ => {}
            }
            let now: NaiveDateTime = s(&step["at"]).parse().unwrap();
            // 設定は、早見表と同じ中身から日報(Python)が取り出す
            let what = if step["what"] == "settings" { json!("quick") } else { step["what"].clone() };
            let given = json!({"act": what, "body": plain(&step["body"]), "path": path, "copies": root.join("写し"), "caches": [root.join("無い").join("x.json"), cache], "who": ["PC-1", "使う人"], "edits": edits});
            let said: Arc<Mutex<Vec<J>>> = Arc::default();
            let keep = said.clone();
            let got = log::with(Arc::new(move |name, level, text| {
                if name != "nippou.source_db" {
                    keep.lock().unwrap().push(json!([name, level.name(), text]));
                }
            }), || nippou::ask("vc", &given, now));
            let at = |what: &str| format!("場面{n}({kind}) {i} {what} {} {}", step["what"], step["body"]);
            let (status, answer) = match got {
                Ok(v) => (v["status"].clone(), v["body"].clone()),
                Err(_) => (json!(500), J::Null),             // 日報(Python)が、いままでどおりの失敗を出す
            };
            d.same(|| at("番号"), &step["status"], &status);
            let answer = if step["what"] == "settings" { json!({"place": {}, "grid": answer["grid"], "master": answer["master"]}) } else { answer };
            let mut answer = enc_all(&placed(&answer, root));
            if let Some(grid) = answer.get_mut("grid") {
                grid["can_edit"] = json!(true);
            }
            d.same(|| at("答え"), &step["answer"], &answer);
            if status != 500 {
                d.same(|| at("記録"), &step["logs"], &placed(&json!(*said.lock().unwrap()), root));
            }
            let after = if path.exists() && kind != "壊れた" { tables(&path) } else { BTreeMap::new() };
            let moved: BTreeMap<&String, &J> = after.iter().filter(|(k, v)| first || kept.get(*k) != Some(v)).collect();
            d.same(|| at("マスタ"), &step["tables"], &json!(moved));
            d.same(|| at("無くなった表"), &step["gone"], &json!(kept.keys().filter(|k| !after.contains_key(*k)).collect::<Vec<_>>()));
            (kept, first) = (after, false);
            if !step["cache"].is_null() {
                let text = std::fs::read_to_string(&cache).unwrap();
                d.same(|| at("控え"), &step["cache"], &placed(&serde_json::from_str(&text).unwrap(), root));
            }
            let mut backups: Vec<String> = std::fs::read_dir(folder.join("backup")).into_iter().flatten().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            backups.sort();
            d.same(|| at("日ごとの控え"), &step["backups"], &json!(backups));
        }
    }
    d.end("日4 VC計算");
}
