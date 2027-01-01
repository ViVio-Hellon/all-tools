//! 標準作業時間・ロットを探す・共有保存の履歴の中身が、Python と同じか
#![allow(non_snake_case)]
mod common;


use alltools_biz::nippou;
use chrono::NaiveDateTime;
use common::*;
use serde_json::{json, Value as J};

fn now(g: &J) -> NaiveDateTime {
    s(&g["now"]).parse().unwrap()
}

#[test]
fn 標準作業時間の画面が全件同じ() {
    let g = golden("日3_探す.json");
    let mut d = Diff::default();
    d.same(|| "考え方".into(), &g["guide"], &enc_all(&nippou::ask("standard_guide", &json!({}), now(&g)).unwrap()["view"]));
    for (n, scene) in list(&g["timed"]).iter().enumerate() {
        let temp = Temp::new("timed");
        let path = temp.0.join("標準作業時間.sqlite3");
        if scene["broken"] == true {
            std::fs::write(&path, vec![b'x'; 5000]).unwrap();
        } else if !scene["db"].as_object().unwrap().is_empty() {
            build_db(&path, &scene["db"]);
        }
        let before = std::fs::read(&path).ok();
        for (i, one) in list(&scene["asks"]).iter().enumerate() {
            for what in ["standard", "works", "power"] {
                let line = if what == "works" && one["line"].is_null() { json!("HVC") } else { one["line"].clone() };
                let given = json!({"places": [path], "shown": path, "payload": plain(&one["payload"]), "line": line, "staff": scene["staff"]});
                let got = nippou::ask(what, &given, now(&g)).unwrap();
                d.same(|| format!("場面{n} {i} {what} {line} {}", one["payload"]), &one["answers"][what], &enc_all(&placed(&got, &temp.0)));
            }
        }
        assert!(before == std::fs::read(&path).ok(), "共有の標準作業時間は書き換えない");
    }
    d.end("日3 標準作業時間");
}

#[test]
fn ロットを探すと共有保存の履歴が全件同じ() {
    let g = golden("日3_探す.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["finds"]).iter().enumerate() {
        let temp = Temp::new("find");
        let (local, backups, shared) = (temp.0.join("手元.db"), temp.0.join("控え"), temp.0.join("置き場").join(s(&scene["shared"])));
        make_tables(&local, &g["schema"], &scene["start"]);
        std::fs::create_dir_all(&backups).unwrap();
        if !scene["backup"].is_null() {
            build_db(&backups.join("機側.db"), &scene["backup"]);
        }
        if s(&scene["kind"]) != "届かない" {
            std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
        }
        if s(&scene["kind"]) == "壊れた" {
            std::fs::write(&shared, vec![b'x'; 5000]).unwrap();
        } else if !scene["db"].as_object().unwrap().is_empty() {
            build_db(&shared, &scene["db"]);
        }
        let before = std::fs::read(&shared).ok();
        let lines = ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板"];
        let homes: serde_json::Map<String, J> = lines.iter().map(|l| (l.to_string(), json!({"places": [backups.join(format!("{l}.db"))]}))).collect();
        for (i, one) in list(&scene["asks"]).iter().enumerate() {
            let (lot, push) = (&one[0], &one[1]);
            let at = json!({"places": [shared], "shown": shared, "header": g["tables"][0], "detail": g["tables"][1], "cap": lot["cap"], "seconds": 30});
            let given = json!({"payload": plain(&lot["payload"]), "own_line": "HVC", "editor": lot["editor"], "places": [local], "shared": at, "backups": homes, "most": lot["limit"]});
            let got = nippou::ask("lots", &given, now(&g)).unwrap();
            d.same(|| format!("場面{n} {i} ロット {}", lot["payload"]), &lot["answer"], &enc_all(&placed(&got, &temp.0)));
            let given = json!({"places": [local], "shared": at, "line": push["line"], "start": push["start"], "end": push["end"]});
            let got = nippou::ask("push_log", &given, now(&g)).unwrap();
            d.same(|| format!("場面{n} {i} 履歴"), &push["answer"], &enc_all(&placed(&got, &temp.0)));
        }
        assert!(before == std::fs::read(&shared).ok(), "共有の日報データは書き換えない");
    }
    d.end("日3 ロットを探す・共有保存の履歴");
}

#[test]
fn 共有を決めた秒数で読み終わらなければ手元だけで答える() {
    let g = golden("日3_探す.json");
    let temp = Temp::new("late");
    let (local, shared) = (temp.0.join("手元.db"), temp.0.join("日報.db"));
    let scene = list(&g["finds"]).iter().find(|f| !f["db"].as_object().unwrap().is_empty()).unwrap();
    make_tables(&local, &g["schema"], &scene["start"]);
    build_db(&shared, &scene["db"]);
    let conn = rusqlite::Connection::open(&shared).unwrap();
    let head = s(&g["tables"][0]).replace("{line}", "HVC");
    conn.execute_batch(&format!("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200000) INSERT INTO \"{head}\" (\"報告日\",\"ライン\",\"直\") SELECT '2026年8月1日','HVC','直'||i FROM n")).unwrap();
    let at = json!({"places": [shared], "shown": shared, "header": g["tables"][0], "detail": g["tables"][1], "cap": 2000, "seconds": 0.01});
    let given = json!({"payload": {"lot": "A1", "start": "2026-08-01", "end": "2026-08-31"}, "own_line": "HVC", "editor": false, "places": [local], "shared": at, "most": 200});
    let got = nippou::ask("lots", &given, now(&g)).unwrap();
    assert_eq!(got["view"]["shared"], "timeout");
    assert_eq!(got["view"]["notice"], "共有の日報データを読むのに 0.01秒を超えたので、この端末の分だけ探しました");
}
