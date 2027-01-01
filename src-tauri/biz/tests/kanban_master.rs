//! 看板: マスタ管理・アクセス権限の表・表の中身の入れ替えが、Python と同じ答えを出し、同じ中身を書くか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use alltools_biz::kanban::shared::SharedDb;
use alltools_biz::kanban::{access, line_names, master, panel, refresh};
use common::*;
use serde_json::{json, Map, Value as J};

const ME: (&str, &str) = ("User1", "PC-1");

/// 見本の作り手と同じく、実行のたびに変わる字を消す
fn steady(v: &J, root: &Path) -> J {
    let stamp = regex::Regex::new(r"入れ替える前_\d{8}_\d{6}").unwrap();
    let today = chrono::Local::now().format("%Y/%m/%d").to_string();
    fn walk(v: &J, f: &dyn Fn(&str) -> String) -> J {
        match v {
            J::String(t) => json!(f(t)),
            J::Array(a) => a.iter().map(|x| walk(x, f)).collect(),
            J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), walk(x, f))).collect()),
            other => other.clone(),
        }
    }
    walk(&no_place(v, root), &|t| if t.len() == 19 && t.starts_with(&today) { "<更新>".into() } else { stamp.replace_all(t, "入れ替える前_<時刻>").into() })
}

/// 2つのファイルの、表ぜんぶの中身
fn state(root: &Path) -> BTreeMap<String, J> {
    let mut out = BTreeMap::new();
    for name in ["share.sqlite3", "rights.sqlite3"] {
        let c = rusqlite::Connection::open(root.join(name)).unwrap();
        let tables: Vec<String> = c.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        for t in tables {
            let mut st = c.prepare(&format!("SELECT * FROM [{t}]")).unwrap();
            let n = st.column_count();
            let rows: Vec<J> = st.query_map([], |r| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect::<Result<Vec<_>, _>>()).unwrap().map(|r| r.unwrap().into_iter().map(|v| match v {
                rusqlite::types::Value::Null => J::Null,
                rusqlite::types::Value::Integer(i) => json!(i),
                rusqlite::types::Value::Real(x) => f(x),
                rusqlite::types::Value::Text(t) => json!(t),
                rusqlite::types::Value::Blob(b) => json!({"b": hex(&b)}),
            }).collect()).collect();
            out.insert(format!("{name}/{t}"), J::Array(rows));
        }
    }
    out
}

fn sorted(v: &J) -> J {
    match v {
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), sorted(x))).collect::<BTreeMap<_, _>>().into_iter().collect::<Map<_, _>>()),
        J::Array(a) => a.iter().map(sorted).collect(),
        other => other.clone(),
    }
}

fn place(root: &Path, name: &str) -> String {
    if name.is_empty() { String::new() } else { root.join(name).display().to_string() }
}

/// 見本の1つの手順を、画面から頼まれたときの形で流す
fn play(root: &Path, share: &str, what: &str, args: &J) -> J {
    let access = args["access"] == true;
    let mut given = args.clone();
    let more = json!({"path": place(root, if access { "rights.sqlite3" } else { share }), "login": ME.0, "pc": ME.1, "backup": root.join("backup"), "file": place(root, args["path"].as_str().unwrap_or(""))});
    given.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    if what == "problem" {
        given["path"] = given["file"].clone();
    }
    let base = SharedDb { path: "ほか".into(), cache: root.join("写し"), busy: Duration::from_millis(100), max_retry: 0, copies: Default::default() };
    let done = panel::ask(what, &given, &base, |_, n| Ok(args["unsent"].as_array().is_some_and(|u| u.contains(&json!(n)))));
    let Ok(mut out) = done else { return json!({"crash": done.unwrap_err()}) };
    match what {
        "plan" => ["source_facts", "dest_facts"].iter().for_each(|k| out[*k]["size"] = json!(out[*k]["size"] != 0)),
        "refresh" => {
            out["written_at"] = json!(out["written_at"] != "");
            out["refreshed"] = list(&out["refreshed"]).iter().map(|t| json!([t["name"], t["before"], t["after"]])).collect();
        }
        _ => {}
    }
    steady(&out, root)
}

#[test]
fn マスタ管理と入れ替えが全件同じ() {
    let g = golden("看4_マスタ.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("kanban_master");
        let root: PathBuf = std::fs::canonicalize(&temp.0).unwrap();
        #[cfg(windows)]
        let root: PathBuf = root.display().to_string().trim_start_matches(r"\\?\").into();
        for (name, statements) in scene["made"].as_object().unwrap() {
            make_db(&root.join(name), statements);
            rusqlite::Connection::open(root.join(name)).unwrap().pragma_update(None, "user_version", 1).unwrap();
        }
        std::fs::write(root.join("text.accdb"), "名前だけ変えたファイル".repeat(100)).unwrap();
        let mut last = state(&root);
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let share = if i < scene["moved"].as_u64().unwrap() as usize { "share.sqlite3" } else { s(&scene["share"]) };
            let got = play(&root, share, s(&step[0]), &step[1]);
            d.same(|| format!("場面{n} の {i} {} {}", step[0], step[1]), &sorted(&step[2]), &sorted(&got));
            let now = state(&root);
            let changed: Map<String, J> = now.iter().filter(|(k, v)| last.get(*k) != Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect();
            d.same(|| format!("場面{n} の {i} {} {} で書いた中身", step[0], step[1]), &sorted(&step[3]), &sorted(&changed.into()));
            last = now;
        }
    }
    d.end("マスタ管理と入れ替え");
}

#[test]
fn 権限の言い方とファイルの見分けが同じ() {
    let g = golden("看4_マスタ.json");
    let mut d = Diff::default();
    for w in list(&g["words"]) {
        let t = s(&w[0]);
        d.same(|| format!("権限 {t:?}"), w, &json!([t, access::near_known(t).unwrap_or(""), master::access_note(&t.into()), line_names::hint(t), line_names::check(t)]));
    }
    let temp = Temp::new("kanban_sniff");
    let (jet, text) = (b"\0\x01\0\0Standard Jet DB\0".to_vec(), "名前だけ変えたファイル".repeat(100).into_bytes());
    let made: [(&str, Vec<u8>); 7] = [("空.accdb", vec![]), ("零.accdb", vec![0; 4096]), ("表.accdb", [b"PK\x03\x04".to_vec(), vec![0; 40]].concat()), ("古い.mdb", [b"\xd0\xcf\x11\xe0".to_vec(), vec![0; 40]].concat()),
        ("字.sqlite3", text), ("a.db", b"SQLite format 3\0".to_vec()), ("j.mdb", jet)];
    for (row, (name, raw)) in list(&g["sniff"]).iter().zip(made) {
        std::fs::write(temp.0.join(name), raw).unwrap();
        let got = refresh::sniff(&temp.0.join(name)).map_or_else(|why| why, |k| if k == refresh::Kind::Access { "access" } else { "sqlite" }.into());
        d.same(|| format!("頭 {name}"), row, &json!([name, got]));
    }
    d.end("権限の言い方とファイルの見分け");
}
