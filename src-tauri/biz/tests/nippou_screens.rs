//! 日8 画面の道: 見本と同じ要求を順に送り、答え・手元DB・控え・書いたファイル・記録が Python と同じか
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use alltools_biz::access_bridge::Done;
use alltools_biz::http::{Answer, Ask};
use alltools_biz::log;
use alltools_biz::native::{Inside, Setup};
use alltools_biz::nippou::desk::Now;
use alltools_biz::nippou::front::Nippou;
use common::local::*;
use common::*;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

const TOKEN: &str = "e59088e8a880e89189";
const TOPS: [&str; 8] = ["出力1", "出力2", "速報", "月", "配布設定", "PC1/runtime", "PC1/data", "PC1/work"];

#[test]
fn 画面の字が見本と同じ() {
    let ours = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/texts/nippou_entry.json")).unwrap();
    assert_eq!(golden("日8_画面_字.json"), serde_json::from_str::<J>(&ours).unwrap(), "src/texts/nippou_entry.json を、見本と同じ中身に置き直してください");
}

#[test]
fn 入力画面の道が全件同じ() {
    run("日8_画面_入力.json");
}

#[test]
fn 表の字が見本と同じ() {
    let ours = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/texts/nippou_master.json")).unwrap();
    assert_eq!(golden("日8_画面_表の字.json"), serde_json::from_str::<J>(&ours).unwrap(), "src/texts/nippou_master.json を、見本と同じ中身に置き直してください");
}

#[test]
fn マスタ管理の道が全件同じ() {
    run("日8_画面_マスタ.json");
}

#[test]
fn ページを消す道が全件同じ() {
    run("日8_画面_削除.json");
}

#[test]
fn 計算の画面の道が全件同じ() {
    run("日8_画面_計算.json");
}

#[test]
fn 集計の画面の道が全件同じ() {
    run("日8_画面_集計.json");
}

fn mark(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes)[..8])
}

/// 版が上がるたびに変わるものを伏せる
fn hide(text: &str, me: &Nippou, root: &Path) -> J {
    let (stamp, label, version) = me.names();
    static WHOLE: LazyLock<String> = LazyLock::new(|| s(&serde_json::from_str::<J>(&std::fs::read_to_string(repo().join("config/app.json")).unwrap()).unwrap()["version"]).into());
    static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""size": \d+"#).unwrap());
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{16,}-\d+").unwrap());
    let text = text.replace(&stamp, "<印>").replace(&label, "<版>").replace(&version, "<版>").replace(&*WHOLE, "<全体の版>");
    static FAULT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bE\d{4}-\d{4}-[0-9A-Z]{3}\b").unwrap());
    placed(&json!(FAULT.replace_all(&MARK.replace_all(&SIZE.replace_all(&text, "\"size\": 0"), "<日時の印>"), "<エラー番号>")), root)
}

fn hide_all(v: &J, me: &Nippou, root: &Path) -> J {
    match v {
        J::Object(o) => o.iter().map(|(k, x)| (s(&hide(k, me, root)).to_string(), if k == "size" && x.is_i64() { json!(0) } else { hide_all(x, me, root) })).collect::<serde_json::Map<_, _>>().into(),
        J::Array(a) => a.iter().map(|x| hide_all(x, me, root)).collect(),
        J::String(t) => hide(t, me, root),
        v => v.clone(),
    }
}

fn told(a: &Answer, me: &Nippou, root: &Path) -> J {
    let kind = a.headers.iter().find(|(k, _)| k == "Content-Type").map_or("", |(_, v)| v.as_str());
    let text = || String::from_utf8(a.body.clone()).unwrap();
    if kind.contains("json") {
        return placed(&enc_all(&hide_all(&serde_json::from_str(&text()).unwrap(), me, root)), root);
    }
    if kind.contains("html") {
        let page = json!(s(&hide(&text(), me, root)).replace('\\', "/"));
        return if std::env::var_os("GOLDEN_FULL").is_some() { page } else { json!({"長さ": s(&page).chars().count(), "印": mark(s(&page).as_bytes())}) };
    }
    if kind.starts_with("text/") { placed(&json!(text()), root) } else { json!(hex(&Sha256::digest(&a.body))) }
}

fn put_files(root: &Path, me: &Nippou) -> BTreeMap<String, J> {
    let tops: Vec<&str> = TOPS.into_iter().chain(["控え"]).collect();
    let mut out: BTreeMap<String, J> = files_if(root, &tops, |name| !name.contains(".sqlite3") && !name.contains(".lock"));
    for (name, v) in &mut out {
        if name.contains("GW計算記録") {
            *v = json!(s(&hide(&String::from_utf8_lossy(&std::fs::read(root.join(name)).unwrap()), me, root)).replace('\\', "/"));
        } else if name.ends_with(".json") {
            *v = placed(&json!(String::from_utf8_lossy(&std::fs::read(root.join(name)).unwrap())), root);
        }
    }
    out
}

/// 見るDB。名前 → 場所
fn places(root: &Path, watch: &J) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::from([("PC1".to_string(), root.join("PC1/data/nippou_local.sqlite3"))]);
    out.extend(watch.as_array().into_iter().flatten().map(|n| (s(n).to_string(), root.join(s(n)))).filter(|(_, p)| p.exists()));
    let mut dirs = vec![root.join("控え"), root.join("共有"), root.join("PC1/消した日報")];
    while let Some(dir) = dirs.pop() {
        for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|e| e == "sqlite3") {
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), p);
            }
        }
    }
    out
}

fn sql(path: &Path, statements: &J) {
    let mut conn = Connection::open(path).unwrap();
    let all = conn.transaction().unwrap();
    for st in list(statements) {
        let values: Vec<rusqlite::types::Value> = list(st)[1..].iter().map(|v| match value(v) {
            alltools_biz::pynum::Value::Null => rusqlite::types::Value::Null,
            alltools_biz::pynum::Value::Bool(b) => i64::from(b).into(),
            alltools_biz::pynum::Value::Int(i) => i.into(),
            alltools_biz::pynum::Value::Float(x) => x.into(),
            alltools_biz::pynum::Value::Text(t) => t.into(),
            alltools_biz::pynum::Value::Blob(b) => b.into(),
        }).collect();
        all.execute(s(&st[0]), rusqlite::params_from_iter(values)).unwrap();
    }
    all.commit().unwrap();
}

fn run(name: &str) {
    // 環境変数と、プログラムに1つの覚え(VC計算マスタの中身など)を使うので、1本ずつ
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (g, mut d) = (golden(name), Diff::default());
    for (n, scene) in list(&g["場面"]).iter().enumerate() {
        let temp = Temp::new("biz_screens");
        let root = &temp.0;
        let home = root.join("家");
        let refs = home.join("NippouGwRef");
        for dir in [&refs, &root.join("控え"), &root.join("共有"), &root.join("PC1/runtime"), &root.join("PC1/data")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (file, statements) in scene["masters"].as_object().unwrap() {
            make_db(&refs.join(file), statements);
        }
        std::fs::write(root.join("PC1/runtime/user_config.json"), scene["conf"].to_string().replace("<場所>", &root.display().to_string().replace('\\', "\\\\"))).unwrap();
        for (file, body) in scene["plant"].as_object().into_iter().flatten() {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, s(body)).unwrap();
        }
        for (key, value) in [("HOME", &home), ("USERPROFILE", &home), ("NIPPOU_LOCAL_DIR", &root.join("PC1")), ("NIPPOU_DIST_DIR", &root.join("配布設定")), ("ALLTOOLS_LOCAL_DIR", &root.join("複合"))] {
            std::env::set_var(key, value);
        }
        std::env::set_var("COMPUTERNAME", "PC-1");
        std::env::remove_var("USERNAME");
        for (key, value) in scene["envs"].as_object().into_iter().flatten() {
            std::env::set_var(key, s(value));
        }
        for (name, at) in scene["times"].as_object().into_iter().flatten() {
            let file = std::fs::OpenOptions::new().write(true).open(root.join(name)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at.as_u64().unwrap())).unwrap();
        }
        let now = Arc::new(Mutex::new(Now::default()));
        let (says, scripts) = (Arc::new(Mutex::new(Vec::<J>::new())), Arc::new(Mutex::new(Vec::<String>::new())));
        let setup = Setup {
            dir: repo().join("tools/nippou"), bundle: repo(), token: TOKEN.into(), view: "desktop".into(), demo: false, alltools_local: root.join("複合"), alltools_settings: root.join("複合/runtime/settings.json"),
            default_shared: String::new(), claim: Arc::new(|_, _| Ok(Box::new(()))), tell: Arc::new(|_| {}),
        };
        let (at, (answers, kept)) = (now.clone(), (says.clone(), scripts.clone()));
        let me = Nippou::ready_at(setup, Box::new(move || *at.lock().unwrap()), Box::new(move |script, _| {
            let (says, mut scripts) = (answers.lock().unwrap(), kept.lock().unwrap());
            scripts.push(std::fs::read_to_string(script).unwrap().replace("\r\n", "\n"));
            Ok(Done { stdout: s(&says[(scripts.len() - 1) % says.len()]).into(), ..Done::default() })
        }));
        let mut want: BTreeMap<String, J> = BTreeMap::new();
        let mut before = BTreeMap::new();
        // 消した記録の番号は動かすたびに違う。答えに出た順に、見本の番号と対にする
        let mut ids: Vec<(String, String)> = Vec::new();
        for (i, x) in list(&scene["steps"]).iter().enumerate() {
            match s(&x["act"]) {
                "SQL" => {
                    sql(&x["file"].as_str().map_or_else(|| places(root, &J::Null)["PC1"].clone(), |f| root.join(f)), &x["sql"]);
                    want = places(root, &scene["watch"]).iter().map(|(name, path)| (name.clone(), dump(path))).collect();
                    continue;
                }
                "権限" => {
                    me.read_rights();
                    continue;
                }
                "管理者" => {
                    me.set_admin(x["on"] == true);
                    continue;
                }
                _ => {}
            }
            if before.is_empty() {
                before = put_files(root, &me);
            }
            let mono = x["mono"].as_f64().unwrap();
            *now.lock().unwrap() = Now { at: s(&x["now"]).parse().unwrap(), mono, awake: mono };
            *says.lock().unwrap() = x["says"].as_array().cloned().unwrap_or_default();
            scripts.lock().unwrap().clear();
            let mut heads: Vec<(String, String)> = [("Host", "127.0.0.1"), ("X-Tool-Token", TOKEN), ("X-Tab", "た1")].map(|(k, v)| (k.into(), v.into())).into();
            heads.extend(x["heads"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), s(v).to_string())));
            if x.get("body").is_some() {
                heads.push(("Content-Type".into(), "application/json".into()));
            }
            let query = x["query"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), alltools_biz::pyjson::py_str(v))).collect();
            let ask = Ask { method: s(&x["act"]).into(), path: s(&x["path"]).into(), query, headers: heads, body: x.get("body").map_or_else(Vec::new, |b| ids.iter().fold(b.to_string(), |t, (ours, theirs)| t.replace(theirs, ours)).into_bytes()) };
            let heard = Arc::new(Mutex::new(Vec::new()));
            let sink = heard.clone();
            let a = log::with(Arc::new(move |name, level, text| sink.lock().unwrap().push(json!([name, level.name(), text]))), || me.answer(&ask));
            if ask.path.ends_with("/removal/delete") {
                let got: J = serde_json::from_slice(&a.body).unwrap();
                ids.extend(got["ids"].as_array().into_iter().flatten().map(|v| s(v).to_string()).zip(x["told"]["ids"].as_array().into_iter().flatten().map(|v| s(v).to_string())));
            }
            let same_ids = |v: J| -> J { if ids.is_empty() { v } else { serde_json::from_str(&ids.iter().fold(v.to_string(), |t, (ours, theirs)| t.replace(ours, theirs))).unwrap() } };
            let at = || format!("場面{n} {i} {} {} {}", ask.method, ask.path, x["query"]);
            d.same(|| at() + " 番号", &json!([x["status"], x["kind"]]), &json!([a.status, a.headers.iter().find(|(k, _)| k == "Content-Type").map(|(_, v)| v)]));
            d.same(at, &calm(&x["told"]), &calm(&same_ids(told(&a, &me, root))));
            let quiet = ["nippou.access_bridge.importer", "nippou.services.agg_exclude"];
            let heard: Vec<J> = heard.lock().unwrap().iter().filter(|l| l[1] != "DEBUG" && !quiet.contains(&s(&l[0])) && !s(&l[2]).starts_with("集計から除きました"))
                .map(|l| json!([l[0], l[1], s(&hide(s(&l[2]), &me, root)).split('\n').next()])).collect();
            // コイルのマスタが読めないわけは、Python は2行、Rust は1行にまとめて残す
            // 思わぬエラーの1行は、Rust では記録のファイルへ直に書く(答えの番号で引ける)
            let coil = |all: &J| -> J { list(all).iter().filter(|l| !(l[0] == "nippou.app.events" || s(&l[2]).starts_with("コイル縦横") || s(&l[2]).starts_with("コイル割り数を読めません"))).cloned().collect() };
            d.same(|| at() + " 記録", &once(&calm(&coil(&x["logs"]))), &once(&calm(&coil(&json!(heard)))));
            d.same(|| at() + " 台本", &x["scripts"], &placed(&json!(*scripts.lock().unwrap()), root));
            for (name, tables) in x["db"].as_object().into_iter().flatten() {
                let one = want.entry(name.clone()).or_insert_with(|| json!({}));
                for (table, rows) in tables.as_object().unwrap() {
                    one[table] = if rows[0].is_string() { rows[2].clone() } else { rows.clone() };
                }
            }
            let found: BTreeMap<String, J> = places(root, &scene["watch"]).iter().map(|(name, path)| (name.clone(), placed(&dump(path), root))).collect();
            d.same(|| at() + " DB", &calm(&json!(want)), &calm(&same_ids(json!(found))));
            let after = put_files(root, &me);
            let changed: BTreeMap<&String, J> = after.keys().chain(before.keys()).filter(|k| after.get(*k) != before.get(*k)).map(|k| (k, after.get(k).cloned().unwrap_or(J::Null))).collect();
            d.same(|| at() + " ファイル", &x["files"], &json!(changed));
            before = after;
        }
    }
    d.end(name);
}
