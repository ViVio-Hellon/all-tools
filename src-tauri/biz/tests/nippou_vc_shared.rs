//! 共有の VC計算マスタへ書くとき: 2台が同時に・2回送る・途中で切れる・ほかの台が書いている
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use alltools_biz::nippou;
use common::*;
use rusqlite::{types::ValueRef, Connection};
use serde_json::{json, Value as J};

/// 日報は1つのプロセスに1つ。覚えている中身が混ざらないように、1つずつ動かす
static ONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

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

/// 1台ぶんの頼み方(手元の写しと控えは、台ごとに別)
struct Pc {
    root: PathBuf,
    name: String,
}

impl Pc {
    fn ask(&self, act: &str, body: J) -> J {
        let own = self.root.join(&self.name);
        let given = json!({"act": act, "body": body, "path": self.root.join("共有").join("VC計算マスタ.sqlite3"), "copies": own.join("写し"), "caches": [own.join("snap.json")], "who": [self.name, "人"], "edits": 0});
        nippou::ask("vc", &given, "2026-08-30T09:00:00".parse().unwrap()).unwrap()
    }

    fn grid(&self, inside: i64) -> J {
        self.ask("quick-grid", json!({"block": "R575B", "insides": inside.to_string(), "thicknesses": "6,7"}))
    }
}

fn whole(path: &Path) -> (i64, i64) {
    let conn = Connection::open(path).unwrap();
    assert_eq!(conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    let count = |sql: &str| conn.query_row(sql, [], |r| r.get(0)).unwrap();
    (count("SELECT COUNT(*) FROM 早見表値 WHERE 品種名='R575B' AND 内径>=300"), count("SELECT COUNT(DISTINCT 内径) FROM 早見表値 WHERE 品種名='R575B' AND 内径>=300"))
}

/// 1台ぶんの仕事(下の試験が、別のプロセスで動かす)
#[test]
#[ignore = "二台が同時に作り_同時に書いても_抜けない が動かす"]
fn 一台ぶん() {
    let (Some(root), Ok(pc)) = (std::env::var_os("VC_ROOT"), std::env::var("VC_PC")) else { return };
    let me = Pc { root: root.into(), name: format!("PC-{pc}") };
    assert_eq!(me.ask("state", json!({}))["body"]["state"]["master"]["source"], "db", "同時に作っても、どの台も読める");
    let wrote = (0..5).filter(|n| {
        let got = me.grid(300 + pc.parse::<i64>().unwrap() * 10 + n);
        assert!(got["status"] == 200 || got["status"] == 409, "{}", got["body"]["error"]);      // 409 は「ほかで書いている」。画面に出て、押し直せる
        got["status"] == 200
    }).count();
    std::fs::write(me.root.join(format!("{pc}.txt")), wrote.to_string()).unwrap();
}

#[test]
fn 二台が同時に作り_同時に書いても_抜けない() {
    let _alone = alone();
    let temp = Temp::new("vc2");
    let root = &temp.0;
    std::fs::create_dir(root.join("共有")).unwrap();
    let hands: Vec<_> = (0..4).map(|pc| Command::new(std::env::current_exe().unwrap()).args(["--exact", "一台ぶん", "--ignored", "--nocapture"]).env("VC_ROOT", root).env("VC_PC", pc.to_string()).spawn().unwrap()).collect();
    for mut hand in hands {
        assert!(hand.wait().unwrap().success());
    }
    let done: i64 = (0..4).map(|pc| std::fs::read_to_string(root.join(format!("{pc}.txt"))).unwrap().parse::<i64>().unwrap()).sum();
    assert!(done > 0);
    assert_eq!(whole(&root.join("共有").join("VC計算マスタ.sqlite3")), (done * 2, done), "書けたと答えた分だけが、2マスそろって残る");
}

#[test]
fn 同じ物を二回送っても_増えない() {
    let _alone = alone();
    let temp = Temp::new("vc3");
    std::fs::create_dir(temp.0.join("共有")).unwrap();
    let (one, two) = (Pc { root: temp.0.clone(), name: "PC-1".into() }, Pc { root: temp.0.clone(), name: "PC-2".into() });
    assert_eq!(one.grid(300)["status"], 200);
    let path = temp.0.join("共有").join("VC計算マスタ.sqlite3");
    let before = tables(&path);
    for pc in [&one, &two] {
        pc.grid(300);
        assert_eq!(whole(&path), (2, 1));
        assert_eq!(tables(&path)["早見表値"], before["早見表値"]);
    }
    let block = json!({"block": "足す", "new_product": "新", "new_vcatu": "0.05", "insides": "80", "thicknesses": "1"});
    assert_eq!(one.ask("quick-block", block.clone())["status"], 200);
    let after = tables(&path);
    assert_ne!(two.ask("quick-block", block)["status"], 200, "2回目は断る");
    assert_eq!(tables(&path), after);
}

#[test]
fn 書く途中で切れたら_前の中身に戻ってから書く() {
    let _alone = alone();
    let temp = Temp::new("vc4");
    let root = &temp.0;
    std::fs::create_dir(root.join("共有")).unwrap();
    let me = Pc { root: root.clone(), name: "PC-1".into() };
    assert_eq!(me.grid(300)["status"], 200);
    let path = root.join("共有").join("VC計算マスタ.sqlite3");
    let before = tables(&path);

    // ほかの台が書いている最中 → 断る。何も変わらない
    let other = Connection::open(&path).unwrap();
    other.execute_batch("PRAGMA cache_size=1; BEGIN IMMEDIATE").unwrap();
    for n in 0..3000 {
        other.execute("INSERT INTO 変更履歴 (日時, 表, 操作, 変更後) VALUES ('x', 'x', 'x', ?)", [format!("{n:0200}")]).unwrap();
    }
    // その台の通信が、いま切れた(書きかけのファイルと、戻すための控えが残る)
    let (torn, journal) = (std::fs::read(&path), std::fs::read(root.join("共有").join("VC計算マスタ.sqlite3-journal")));
    let Ok(journal) = journal else { panic!("戻すための控えが無い") };
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    let Ok(torn) = torn else { return };                        // Windows では、書いている最中のファイルを読めないことがある
    std::fs::write(&path, &torn).unwrap();
    std::fs::write(root.join("共有").join("VC計算マスタ.sqlite3-journal"), &journal).unwrap();
    assert!(torn.len() > 300_000, "書きかけになっている");

    assert_eq!(me.grid(400)["status"], 200);
    assert_eq!(whole(&path), (4, 2));
    let rows = |t: &BTreeMap<String, J>| list(&t["変更履歴"][2]).len();
    assert!(rows(&tables(&path)) < rows(&before) + 10, "切れた台の書きかけは残らない");
}

#[test]
fn ほかの台が書いている間は断り_終わればすぐ書ける() {
    let _alone = alone();
    let temp = Temp::new("vc5");
    std::fs::create_dir(temp.0.join("共有")).unwrap();
    let me = Pc { root: temp.0.clone(), name: "PC-1".into() };
    me.ask("state", json!({}));
    let path = temp.0.join("共有").join("VC計算マスタ.sqlite3");
    let before = tables(&path);
    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let got = me.grid(300);
    assert_eq!(got["status"], 409, "{got}");
    drop(other);
    assert_eq!(tables(&path), before);
    assert_eq!(me.grid(300)["status"], 200);
}
