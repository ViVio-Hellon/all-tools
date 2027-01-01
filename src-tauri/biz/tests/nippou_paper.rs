//! 直の紙・下見・出力先に残す紙・保存した直と控えの一覧が、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::Path;

use alltools_biz::nippou;
use common::*;
use serde_json::{json, Value as J};

const CSS: &str = include_str!("../src/nippou/paper.css");

/// 長い見た目の決まりと、OS ごとに違う失敗の文を除く(見本の `paper_cut` と同じ)
fn cut(html: &str, root: &Path) -> String {
    let html = html.replace("\r\n", "\n").replace(CSS, "<見た目>").replace(root.to_str().unwrap(), "<場所>").replace('\\', "/");
    for mark in ["残せませんでした: ", "残せなかったページ: "] {
        if let Some((head, tail)) = html.split_once(mark) {
            return format!("{head}{mark}…{}", &tail[tail.find("</span>").unwrap()..]);
        }
    }
    html
}

fn saved(base: &Path, root: &Path) -> J {
    fn walk(dir: &Path, base: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
        for e in std::fs::read_dir(dir).into_iter().flatten() {
            let path = e.unwrap().path();
            if path.is_dir() {
                walk(&path, base, root, out);
            } else {
                out.insert(path.strip_prefix(base).unwrap().to_str().unwrap().replace('\\', "/"), cut(&std::fs::read_to_string(&path).unwrap(), root));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(base, base, root, &mut out);
    json!(out)
}

#[test]
fn 直の紙と一覧が全件同じ() {
    let g = golden("日7_紙.json");
    assert_eq!(s(&g["style"]), CSS.replace("\r\n", "\n"), "紙の見た目の決まり");
    let now = s(&g["now"]).parse().unwrap();
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("paper");
        let root = &temp.0;
        let (local, backup, shared) = (root.join("手元.db"), root.join("控え.db"), root.join("置き場").join(s(&scene["shared"])));
        let conn = make_tables(&local, &g["schema"], &scene["start"]);
        let index = |conn: &rusqlite::Connection| list(&g["indexes"]).iter().for_each(|sql| conn.execute_batch(s(sql)).unwrap());
        index(&conn);
        drop(conn);
        if !scene["backup"].is_null() {
            build_db(&backup, &scene["backup"]);
            index(&rusqlite::Connection::open(&backup).unwrap());
        }
        if s(&scene["kind"]) != "届かない" {
            std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
        }
        if s(&scene["kind"]) == "壊れた" {
            std::fs::write(&shared, vec![b'x'; 5000]).unwrap();
        } else if !scene["db"].as_object().unwrap().is_empty() {
            build_db(&shared, &scene["db"]);
        }
        let all = || [&backup, &shared].map(|p| std::fs::read(p).ok());
        let before = all();
        for (i, one) in list(&scene["asks"]).iter().enumerate() {
            let a = &one["given"];
            let (act, base) = (s(&a["act"]), root.join(s(&a["save"])));
            match s(&a["blocked"]) {
                "" => {}
                "." => std::fs::write(&base, "ふさぐ").unwrap(),
                inner => std::fs::create_dir_all(base.join(inner)).unwrap(),
            }
            let mut given = a.clone();
            for (name, v) in [("places", json!([local])), ("at", g["at"].clone()), ("shared", json!({"places": [shared], "shown": shared, "header": g["tables"][0], "detail": g["tables"][1], "seconds": 30})),
                              ("save", if s(&a["save"]).is_empty() { json!("") } else { json!(base) }), ("backup", if a["editor"] == true || act == "shelf" { json!([backup]) } else { json!([]) })] {
                given[name] = v;
            }
            let mut got = nippou::ask("paper", &given, now).unwrap()["view"].clone();
            let at = || format!("場面{n} {i} {a}");
            match act {
                "report" if got.get("html").is_some() => got = json!({"html": cut(s(&got["html"]), root)}),
                "keep" => got["errors"] = list(&got["errors"]).iter().map(|e| json!(s(e).split(": ").next())).collect(),
                _ => {}
            }
            let got: J = if got.get("html").is_some() { got } else { serde_json::from_str(&placed(&got, root).to_string().replace("\\\\", "/")).unwrap() };
            d.same(at, &one["answer"], &got);
            if !s(&a["save"]).is_empty() && base.is_dir() {
                d.same(|| at() + " 残した紙", &one["files"], &saved(&base, root));
            }
        }
        assert!(before == all(), "控えと共有は書き換えない");
    }
    d.end("日7 直の紙と一覧");
}
