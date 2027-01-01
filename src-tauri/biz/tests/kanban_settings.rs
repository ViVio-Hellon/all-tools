//! 看板: 設定画面。設定ファイル・配布設定・権限・管理者パスワードを、Python と同じ順に流して比べる
#![allow(non_snake_case)]
mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use alltools_biz::kanban::desk::Desk;
use alltools_biz::kanban::store::Source;
use alltools_biz::log;
use alltools_biz::pyjson::{dumps, dumps_indent};
use chrono::NaiveDateTime;
use common::kanban::{local, shared};
use common::*;
use regex::Regex;
use serde_json::{json, Value as J};
use sha2::Digest;

const LOGS: [&str; 7] = ["kanban.app.routes.settings", "kanban.config", "kanban.distribution", "kanban", "kanban.fs_browse", "kanban.launcher", "kanban.app"];

struct Room {
    root: PathBuf,
    masks: Vec<(Regex, &'static str)>,
}
impl Room {
    fn new(root: &Path) -> Self {
        let masks = [(r"[0-9a-f]{32}\$[0-9a-f]{64}", "<撹拌>"), (r#"\[(Errno|WinError) \d+\][^"]*?'.*?'"#, "<失敗>"), (r"入れ替える前_\d{8}_\d{6}", "入れ替える前_<時刻>"), (r#"[A-Za-z][^()"]* at line \d+ column \d+"#, "<形の誤り>")];
        Self { root: root.into(), masks: masks.into_iter().map(|(p, to)| (Regex::new(p).unwrap(), to)).collect() }
    }
    fn at(&self) -> String {
        dumps(&json!(self.root.display().to_string())).trim_matches('"').into()
    }
    fn place(&self, v: &J) -> J {
        serde_json::from_str(&dumps(v).replace("<場所>", &self.at())).unwrap()
    }
    fn mask(&self, mut text: String) -> String {
        for (p, to) in &self.masks {
            text = p.replace_all(&text, *to).into_owned();
        }
        text
    }
    fn steady(&self, v: &J) -> String {
        let text = dumps(v).replace(&self.at(), "<場所>");
        // 場所のあとに続く区切りは、どの OS でも `/` にそろえる(見本は Linux で作る)
        let text = ["梱包資材マスタ", "看板マスタ", "看板履歴"].iter().fold(text, |t, n| t.replace(&format!("参照用ファイル\\\\{n}"), &format!("参照用ファイル/{n}")));
        self.mask(Regex::new(r#"<場所>[^"\\<>]*(?:\\\\[^"\\<>]*)+"#).unwrap().replace_all(&text, |c: &regex::Captures| c[0].replace("\\\\", "/")).into_owned())
    }
    fn json(&self, v: &J) -> J {
        serde_json::from_str(&self.steady(v)).unwrap()
    }
    /// 設定ファイル1つ。JSON なら中身と、書き方(字下げ2)が同じか
    fn file(&self, name: &str) -> J {
        let path = self.root.join(name);
        if path.is_dir() {
            return json!("フォルダ");
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return J::Null;
        };
        let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        match serde_json::from_str::<J>(text.trim_start_matches('\u{feff}')) {
            Ok(data) => json!({"json": self.json(&data), "indent": text == dumps_indent(&data, 2)}),
            Err(_) => json!({"text": serde_json::from_str::<J>(&self.steady(&json!(text))).unwrap()}),
        }
    }
    fn put(&self, name: &str, what: &J) {
        let path = self.root.join(name);
        if path.is_dir() {
            std::fs::remove_dir(&path).unwrap();
        }
        if what.is_null() || what["dir"] == true {
            let _ = std::fs::remove_file(&path);
            if !what.is_null() {
                std::fs::create_dir(&path).unwrap();
            }
            return;
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = what["text"].as_str().map_or_else(|| dumps_indent(&what["json"], 2), String::from);
        std::fs::write(&path, format!("{}{text}", if what["bom"] == true { "\u{feff}" } else { "" })).unwrap();
    }
}

/// 版・時計・大きさで変わる値を、形だけにする
fn hush(v: &mut J) {
    let Some(o) = v.as_object_mut() else {
        return;
    };
    for key in ["admin_unlock_remaining_sec", "shared_db_size", "started_at", "written_at", "roots"] {
        if let Some(x) = o.get_mut(key) {
            *x = json!(!(x.is_null() || *x == "" || x.as_f64() == Some(0.0) || x.as_array().is_some_and(Vec::is_empty)));
        }
    }
    if let Some(n) = o.get_mut("shared_db_copies") {
        *n = J::Null; // 写した回数は、目安
    }
    if let Some(p) = o.get_mut("plan").and_then(J::as_object_mut) {
        for key in ["source_facts", "dest_facts"] {
            p.insert(key.into(), J::Null);
        }
    }
}

#[test]
fn 設定画面の答えと書いたものが全件同じ() {
    let g = golden("看4_設定.json");
    let scenes = list(&g["scenes"]);
    // 場面どうしは関わらないので、4つに分けて同時に流す
    let mut d = Diff::default();
    std::thread::scope(|sc| {
        let parts: Vec<_> = (0..4).map(|k| sc.spawn(move || run(scenes, k))).collect();
        for p in parts {
            let part = p.join().unwrap();
            d.checked += part.checked;
            d.bad.extend(part.bad);
        }
    });
    d.end("看4 設定画面");
}

fn run(scenes: &[J], part: usize) -> Diff {
    let mut d = Diff::default();
    let stamp = Regex::new(r"\d{14}").unwrap();
    for (n, scene) in scenes.iter().enumerate().filter(|(n, _)| n % 4 == part) {
        let tmp = Temp::new("kanban_settings");
        let root = tmp.0.canonicalize().map(|p| PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))).unwrap();
        let room = Room::new(&root);
        for (name, made) in scene["made"].as_object().unwrap() {
            make_db(&root.join(name), made);
        }
        std::fs::write(root.join("字.sqlite3"), "名前だけ変えたファイル".repeat(100)).unwrap();
        for dir in ["並び/b", "並び/A", "並び/深い/所", "出力", "PC-1"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for name in ["並び/x.sqlite3", "並び/Y.DB", "並び/z.txt", "並び/古い.accdb"] {
            std::fs::write(root.join(name), "1").unwrap();
        }
        room.put("PC-1/config.json", &json!({"text": dumps(&room.place(&scene["first"]))}));
        let clock = Arc::new(Mutex::new(NaiveDateTime::default()));
        let (now, count) = (clock.clone(), AtomicU32::new(0));
        let source = Source { now: Arc::new(move || *now.lock().unwrap()), uid: Arc::new(move || format!("u{:05}", count.fetch_add(1, Ordering::SeqCst) + 1)) };
        let mut desk: Option<Arc<Desk>> = None;
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            *clock.lock().unwrap() = s(&step[0]).parse().unwrap();
            let (what, given) = (s(&step[1][0]), room.place(&step[1][1]));
            let heard: Arc<Mutex<Vec<J>>> = Arc::default();
            let keep = heard.clone();
            let mut got = log::with(Arc::new(move |name: &str, level: log::Level, t: &str| {
                if LOGS.contains(&name) && level.name() != "DEBUG" && !t.starts_with("起動時の取り込み: ") {
                    keep.lock().unwrap().push(json!([name, level.name(), t.split('\n').next().unwrap()]));
                }
            }), || match what {
                "opening" => {
                    for ask in list(&given) {
                        let (what, mut given) = (s(&ask[0]), ask[1].clone());
                        if what == "open" {
                            given["cache"] = json!(format!("{}/PC-1/手元/cache", root.display()));
                            desk = Some(Desk::open(&given, source.clone()).unwrap());
                        } else {
                            desk.as_ref().unwrap().ask(what, &given).unwrap();
                        }
                    }
                    J::Null
                }
                "write" => {
                    room.put(s(&given[0]), &given[1]);
                    J::Null
                }
                "hide" => {
                    let (a, b) = (root.join("看板マスタ.sqlite3"), root.join("よけた"));
                    if given == true { std::fs::rename(a, b).unwrap() } else { std::fs::rename(b, a).unwrap() }
                    J::Null
                }
                what => desk.as_ref().unwrap().ask(what, &given).unwrap_or_else(|e| json!({"err": e})),
            });
            let want = &step[2];
            if what != "settings" {
                got = J::Null;
            } else if want["err"] == 500 {
                got = if got["err"].is_string() { want.clone() } else { got };
            } else if let Some(o) = got.as_object_mut() {
                o.remove("scene");
                hush(&mut o["body"]);
            }
            let name = || format!("場面{n} {i} {what} {}", step[1][1]["route"]);
            let mut got = room.json(&got);
            if let Some(up) = got.pointer_mut("/body/parent").filter(|p| p.as_str().is_some_and(|t| !t.is_empty() && !t.starts_with("<場所>"))) {
                *up = json!("<上>");
            }
            d.same(|| format!("{} の答え", name()), want, &got);
            d.same(|| format!("{} の記録", name()), if i == 0 { &J::Null } else { &step[3] }, &if i == 0 { J::Null } else { room.json(&J::Array(heard.lock().unwrap().clone())) });
            let desk = desk.as_ref().unwrap();
            let (line, view) = desk.scene();
            d.same(|| format!("{} の担当ライン", name()), &step[4], &json!([line, view]));
            for (file, want) in step[5].as_object().unwrap() {
                d.same(|| format!("{} の {file}", name()), want, &room.file(file));
            }
            let mut kept: Vec<String> = std::fs::read_dir(root.join("PC-1")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("config.json."))
                .map(|n| stamp.replace_all(&n, "<時刻>").into_owned()).collect();
            kept.sort();
            kept.dedup();
            d.same(|| format!("{} のよけたもの", name()), &step[6], &json!(kept));
            let dbs = |d: &mut Diff, what: &str, want: &J, got: J| {
                let text = room.steady(&got);
                let sha = hex(&sha2::Sha256::digest(&text))[..16].to_string();
                d.same(|| format!("{} の{what}", name()), want, &json!(if want.as_str().is_some_and(|w| w.len() == 16) { sha } else { text }));
            };
            let mut mine = local(&root.join("PC-1/kanban.sqlite3"));
            for row in mine[0].as_array_mut().unwrap().iter_mut().filter(|r| r[0] == "last_import_problem") {
                row[1] = json!(s(&room.json(&row[1])).chars().take(60).collect::<String>());
            }
            // 権限の控えは、字の中の JSON。中の場所もそろえる
            for row in mine[0].as_array_mut().unwrap().iter_mut().filter(|r| r[0] == "access_rules") {
                row[1] = json!(dumps(&room.json(&serde_json::from_str(s(&row[1])).unwrap())));
            }
            dbs(&mut d, "手元DB", &step[7], mine);
            dbs(&mut d, "共有DB", &step[8], ["看板マスタ.sqlite3", "看板マスタ2.sqlite3", "看板履歴.sqlite3", "梱包資材マスタ.sqlite3", "看板履歴2.sqlite3"].iter().map(|n| shared(&root.join(n))).collect());
            if d.bad.len() > 3 {
                break;
            }
        }
    }
    d
}
