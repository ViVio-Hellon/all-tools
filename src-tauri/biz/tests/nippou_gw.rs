//! 梱包資材の重さ(GW)の計算・内訳・図・印刷・記録・ロット検索が、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use alltools_biz::{log, nippou};
use chrono::{Local, NaiveDateTime, TimeZone};
use common::*;
use regex::Regex;
use serde_json::{json, Value as J};

static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+-\d+$").unwrap());
static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""size": \d+"#).unwrap());
static REASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(Errno|WinError) \d+\][^':]*:").unwrap());

/// 実行のたびに変わるもの(大きさ・時刻の印・OS の言い方・場所)を消す
fn hide(v: &J, root: &Path) -> J {
    match v {
        J::String(t) => {
            let t = t.replace("\\\\", "\\").replace(&root.display().to_string(), "<場所>");
            let t = if cfg!(windows) { slashes(&t) } else { t };
            json!(SIZE.replace_all(&REASON.replace_all(&t, "<理由>:"), "\"size\": 0"))
        }
        J::Array(a) => a.iter().map(|x| hide(x, root)).collect(),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), match x {
            J::String(t) if matches!(k.as_str(), "stamp" | "master_stamp") && STAMP.is_match(t) => json!("<印>"),
            J::Number(_) if k == "size" => json!("<大きさ>"),
            x => hide(x, root),
        })).collect()),
        v => v.clone(),
    }
}

/// `<場所>` に続く道の区切りだけを `/` に
fn slashes(t: &str) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<場所>[^ "',)(:]*"#).unwrap());
    PLACE.replace_all(t, |c: &regex::Captures<'_>| c[0].replace('\\', "/")).into_owned()
}

/// `12.0` と `12` は、画面(JavaScript)では同じ数
fn alike(v: &J) -> J {
    match v {
        J::Object(o) => match o.get("f").and_then(J::as_str).and_then(|t| t.strip_suffix(".0")).and_then(|t| t.parse::<i64>().ok()) {
            Some(n) if o.len() == 1 => json!(n),
            _ => J::Object(o.iter().map(|(k, x)| (k.clone(), alike(x))).collect()),
        },
        J::Array(a) => a.iter().map(alike).collect(),
        v => v.clone(),
    }
}

fn written(root: &Path) -> BTreeMap<String, J> {
    ["手元", "共有"].iter().flat_map(|name| std::fs::read_dir(root.join(name).join("GW計算記録")).into_iter().flatten().flatten().map(move |e| {
        (format!("{name}/GW計算記録/{}", e.file_name().to_string_lossy()), hide(&json!(std::fs::read_to_string(e.path()).unwrap()), root))
    })).collect()
}

#[test]
fn GW計算が全件同じ() {
    let g = golden("日4_GW.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("gw");
        let root = &temp.0;
        for folder in ["一つ目", "二つ目"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        for (name, tables) in scene["files"].as_object().unwrap() {
            let path = root.join(name);
            if tables == "壊れた" { std::fs::write(&path, vec![b'x'; 3000]).unwrap() } else { build_db(&path, tables) }
        }
        let heavy = root.join("一つ目").join("梱包資材マスタ.sqlite3");
        if let Ok(at) = s(&scene["heavy_at"]).parse::<NaiveDateTime>() {
            std::fs::File::options().write(true).open(&heavy).unwrap().set_modified(Local.from_local_datetime(&at).unwrap().into()).unwrap();
        }
        for name in list(&scene["blocked"]) {
            std::fs::create_dir(root.join(s(name))).unwrap();
            std::fs::write(root.join(s(name)).join("GW計算記録"), "").unwrap();
        }
        let paths = |name: &str| list(&scene["paths"][name]).iter().map(|p| root.join(s(p))).collect::<Vec<_>>();
        let shared = if scene["shared"] == true { json!(root.join("共有").join("GW計算記録")) } else { json!("") };
        let record = json!({"local": [root.join("無い").join("data").join("GW計算記録"), root.join("手元").join("GW計算記録")], "shared": shared, "pc": "PC_1", "user": "使う人", "line": scene["line"], "versions": scene["versions"], "format": scene["format"]});
        let mut problems = json!({"local": "", "shared": ""});
        let mut last = BTreeMap::new();
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let now: NaiveDateTime = s(&step["at"]).parse().unwrap();
            let given = json!({"act": step["what"], "body": plain(&step["body"]), "copies": root.join("写し"), "lots": paths("SIKALOT"), "allocations": paths("SIKAHIKI"), "orders": paths("SIKAODR"), "table": "仕掛",
                               "material": heavy, "material_table": "資材", "vc_table": "VC", "wait": 0.0, "record": record, "rules": g["rules"], "pet_customers": g["pet_customers"], "pet_specs": g["pet_specs"]});
            let said: Arc<Mutex<Vec<J>>> = Arc::default();
            let keep = said.clone();
            let got = log::with(Arc::new(move |name, level, text| {
                if name != "nippou.source_db" {
                    keep.lock().unwrap().push(json!([name, level.name(), text]));
                }
            }), || nippou::ask("gw", &given, now));
            let at = |what: &str| format!("場面{n} {i} {what} {} {}", step["what"], step["body"]);
            if step["status"] == 500 || step["strange"] == true {
                d.same(|| at("任せる"), &json!(true), &json!(got.is_err()));        // 日報(Python)が、いままでどおりに答える
                continue;
            }
            let got = got.unwrap_or_else(|e| json!({"status": e}));
            d.same(|| at("番号"), &step["status"], &got["status"]);
            d.same(|| at("答え"), &alike(&step["answer"]), &alike(&hide(&enc_all(&got["body"]), root)));
            let logs: Vec<J> = said.lock().unwrap().iter().filter(|l| l[1] != "ERROR").cloned().collect();
            d.same(|| at("記録"), &step["logs"], &hide(&json!(logs), root));
            if let Some(p) = got.get("problems") {
                problems = p.clone();
            }
            d.same(|| at("書けなかったわけ"), &step["problems"], &hide(&problems, root));
            let files = written(root);
            let changed: BTreeMap<&String, &J> = files.iter().filter(|(k, v)| last.get(*k) != Some(*v)).collect();
            d.same(|| at("ファイル"), &step["files"], &json!(changed));
            last = files;
        }
    }
    d.end("日4 GW計算");
}
