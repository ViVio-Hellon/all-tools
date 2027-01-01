//! 見るだけの画面(集計・グラフ・内訳番号99)の中身が、Python と同じか
#![allow(non_snake_case)]
mod common;

use alltools_biz::nippou;
use chrono::NaiveDateTime;
use common::*;
use rusqlite::params_from_iter;
use serde_json::{json, Value as J};

const LINES: [&str; 3] = ["HVC", "機側", "中板"];

#[test]
fn 見るだけの画面が全件同じ() {
    let g = golden("日3_集計.json");
    let now: NaiveDateTime = s(&g["now"]).parse().unwrap();
    let (mut d, mut lacking) = (Diff::default(), 0);
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("view");
        let local = temp.0.join("手元.db");
        let conn = make_tables(&local, &g["schema"], &scene["start"]);
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA user_version=1").unwrap();
        for st in list(&scene["edits"]) {
            match list(st).len() {
                1 => conn.execute_batch(s(&st[0])).unwrap(),
                _ => drop(conn.execute(s(&st[0]), params_from_iter(list(st)[1..].iter().map(value))).unwrap()),
            }
        }
        let before = std::fs::read(&local).unwrap();
        let place = json!({"places": [temp.0.join("無い.db"), local], "copied": scene["copied"]});
        let ask = |what: &str, given: J| {
            let mut all = place.clone();
            all.as_object_mut().unwrap().extend(given.as_object().unwrap().clone());
            let got = nippou::ask(what, &all, now).unwrap();
            if got.get("lacking").is_none() {
                return (got["view"].clone(), false);
            }
            all["fill"] = scene["fill"].clone();
            (nippou::ask(what, &all, now).unwrap()["view"].clone(), true)
        };
        for (i, one) in list(&scene["asks"]).iter().enumerate() {
            let (a, want) = (&one["ask"], &one["answers"]);
            let target = if a["target"].is_null() { J::Null } else { json!(float(&a["target"])) };
            let at = |what: &str| format!("場面{n} {i} {what} {a}");
            let (agg, short) = ask("agg", a.clone());
            lacking += i32::from(short);
            d.same(|| at("集計"), &want["agg"], &enc_all(&agg));
            let mut given = a.clone();
            given["target"] = target;
            given["parts"] = json!(["dashboard", "history", "today"]);
            let graph = ask("graph", given).0;
            for part in ["dashboard", "history", "today"] {
                d.same(|| at(part), &want[part], &enc_all(&graph[part]));
            }
            let missing = json!({"line": "無い", "places": [temp.0.join("無い.db")], "copied": true, "shown": "どこか"});
            let lines: Vec<J> = LINES.iter().map(|l| json!({"line": l, "places": place["places"], "copied": scene["copied"]})).chain([missing]).collect();
            let start = if a["mode"] == "day" { "" } else { s(&a["start"]) };
            d.same(|| at("99"), &want["code99"], &enc_all(&ask("code99", json!({"lines": lines, "line": a["line"], "start": start, "end": a["end"], "today": now.date().to_string()})).0));
        }
        assert!(before == std::fs::read(&local).unwrap() || scene["copied"] == false, "ほかのラインの控えは書き換えない");
    }
    assert!(lacking > 0, "足りない集計を作る場面がありません");
    d.end("日3 集計・グラフ・内訳番号99");
}
