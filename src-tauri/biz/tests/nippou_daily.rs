//! 日ごとの集計CSV が、Python と同じ中身・同じ場所に置かれるか
#![allow(non_snake_case)]
mod common;

use std::path::Path;

use alltools_biz::nippou;
use common::*;
use rusqlite::params_from_iter;
use serde_json::json;

#[test]
fn 日ごとの集計CSVが全件同じ() {
    let g = golden("日6_集計CSV.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("daily");
        let root = &temp.0;
        std::fs::write(root.join("ファイル"), "x").unwrap();
        let local = root.join("手元.db");
        let conn = make_tables(&local, &g["schema"], &scene["start"]);
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            for st in list(&step["edit"]) {
                conn.execute(s(&st[0]), params_from_iter(list(st)[1..].iter().map(value))).unwrap();
            }
            if let Some(path) = step["old"][1].as_str().map(|p| p.replace("<場所>", &root.display().to_string())) {
                let path = Path::new(&path);
                match s(&step["old"][0]) {
                    "場所" if !path.exists() => std::fs::create_dir_all(path).unwrap(),
                    "無" => drop(std::fs::remove_file(path)),
                    "字" => {
                        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                        std::fs::write(path, "前の版").unwrap();
                    }
                    _ => {}
                }
            }
            let mut given = step["given"].clone();
            given["base"] = json!(s(&given["base"]).replace("<場所>", &root.display().to_string()));
            given["places"] = json!([root.join("無い.db"), local]);
            let mut told = nippou::ask("csv_day", &given, Default::default()).unwrap();
            if told.get("failed").is_some() {
                told = json!({"failed": true});
            }
            let at = |what: &str| format!("場面{n} {i} {what} {}", step["given"]);
            d.same(|| at("答え"), &step["told"], &no_place(&told, root));
            d.same(|| at("ファイル"), &step["files"], &files(root, &["月", "二", "三"]));
        }
    }
    d.end("日6 日ごとの集計CSV");
}
