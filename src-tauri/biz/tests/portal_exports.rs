//! 入2 大設定の「4ツールの分もまとめて書き出す」(見本: 各ツールの `export_distribution.py` を本物のまま起こした答え)

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use alltools_biz::native::Setup;
use alltools_biz::portal::exports::export;
use alltools_biz::pyos::host_name;
use common::*;
use serde_json::{json, Map, Value as J};

const LOCALS: [(&str, &str); 5] = [("NIPPOU_LOCAL_DIR", "日報"), ("KANBAN_LOCAL_DIR", "看板"), ("CALENDAR_LOCAL_DIR", "暦"), ("INSPECTION_LOCAL_DIR", "点検"), ("KANBAN_CONFIG", "看板.json")];

fn own(tool: &str) -> &'static str {
    match tool {
        "nippou" => "日報/runtime/user_config.json",
        "kanban" => "看板.json",
        "calendar" => "暦/data/settings.json",
        _ => "点検/data/user_settings.json",
    }
}

fn remove(path: &Path) {
    if path.is_dir() {
        std::fs::remove_dir_all(path).unwrap();
    } else {
        let _ = std::fs::remove_file(path);
    }
}

fn write(path: &Path, text: &J) {
    if let Some(text) = text.as_str() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

/// 日時と PC の名前・場所を伏せた中身。Windows では改行を見本にそろえる
fn hide(text: &str, home: &Path) -> J {
    let made = regex::Regex::new(r"\d{4}[-/]\d\d[-/]\d\d \d\d:\d\d(:\d\d)?").unwrap();
    let text = s(&placed(&json!(text), home)).replace(&host_name(), "<PC>");
    let text = made.replace_all(&text, "<日時>").into_owned();
    // OS が断った文は、Windows と Linux で番号と言葉が違う
    let why = regex::Regex::new(r"\[(Errno|WinError) \d+\] [^:]*:").unwrap();
    json!(if cfg!(windows) { why.replace_all(&text.replace('\r', ""), "[断り]:").into_owned() } else { text })
}

fn all(at: &Path, home: &Path) -> J {
    let (mut out, mut dirs) = (BTreeMap::new(), vec![at.to_path_buf()]);
    while let Some(dir) = dirs.pop() {
        for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(at).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(name, hide(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()), home));
            }
        }
    }
    json!(out)
}

#[test]
fn 四つのツールの書き出しは前の処理と同じ() {
    let (temp, mut diff) = (Temp::new("exports"), Diff::default());
    let (home, root) = (temp.0.clone(), temp.0.join("一式"));
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config").join("tools.json"), "{}").unwrap();
    let version = regex::Regex::new(r#"("version": ")[^"]*"#).unwrap();
    for tool in ["nippou", "kanban", "calendar", "inspection"] {
        for name in ["app.json", "inspection.json"] {
            let from = repo().join("tools").join(tool).join("config").join(name);
            if from.is_file() {
                std::fs::create_dir_all(root.join("tools").join(tool).join("config")).unwrap();
                let text = std::fs::read_to_string(from).unwrap();
                let text = version.replace(&text, "${1}9.8.7").into_owned();
                std::fs::write(root.join("tools").join(tool).join("config").join(name), text).unwrap();
            }
        }
    }
    for (name, value) in LOCALS {
        std::env::set_var(name, home.join(value));
    }
    std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home);
    let setup = Setup {
        dir: root.clone(), bundle: root.clone(), token: String::new(), view: "desktop".into(), demo: false, alltools_local: home.join("入口"), alltools_settings: home.join("入口.json"),
        default_shared: String::new(), exe: String::new(), claim: Arc::new(|_, _| Err(false)), tell: Arc::new(|_| {}),
    };
    for (at, one) in list(&golden("入_書き出し.json")["場面"]).iter().enumerate() {
        let id = s(&one["tool"]);
        let (dir, mine) = (root.join("tools").join(id), home.join(own(id)));
        let folder = dir.join("配布設定");
        LOCALS.iter().map(|l| home.join(l.1)).chain([folder.clone()]).for_each(|p| remove(&p));
        write(&mine, &one["mine"]);
        one["before"].as_object().unwrap().iter().for_each(|(k, v)| write(&folder.join(k), v));
        let e = export(&setup, id, &dir);
        let (kept, want) = (if id == "inspection" { J::Null } else { json!(e.kept) }, &one["answer"]);
        let text = |v: &J| hide(s(v), &home);
        diff.same(|| format!("場面{at} {id} の答え"), &json!([want["ok"], text(&want["message"]), want["reason"], want.get("applied").unwrap_or(&json!([])), want.get("kept").filter(|k| !k.is_null()).unwrap_or(&kept)]),
                  &json!([e.ok, hide(&e.message, &home), e.reason, e.applied, kept]));
        diff.same(|| format!("場面{at} {id} の配布設定"), &clear(&one["made"]), &all(&folder, &home));
        let (now, want) = (std::fs::read(&mine).map_or(J::Null, |b| hide(&String::from_utf8_lossy(&b), &home)), one["own"].as_str().map_or(J::Null, |t| hide(t, &home)));
        diff.same(|| format!("場面{at} {id} のこの端末の設定"), &want, &now);
    }
    diff.end("書き出し");
}

fn clear(files: &J) -> J {
    files.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().filter(|_| cfg!(windows)).map_or_else(|| v.clone(), |t| json!(t.replace('\r', ""))))).collect::<Map<_, _>>().into()
}
