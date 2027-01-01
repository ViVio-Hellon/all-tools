//! 土8: JSON の読み方と、管理者以外停止(`remote_stop.py`)が Python と同じか
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use alltools_biz::log::{self, Level};
use alltools_biz::pyjson_read::{decode, loads};
use alltools_biz::remote_stop::{Clock, Desk, Hooks, Refused, Setup, Times, Watcher};
use common::{golden, list, no_place, s, tree, unhex, Diff, Temp};
use serde_json::{json, Value as J};

#[test]
fn json_の読み方() {
    let (g, mut d) = (golden("土8_JSON.json"), Diff::default());
    for row in list(&g["読む"]) {
        let want = common::plain(&row[1]);
        let got = loads(s(&row[0])).map_or_else(|e| json!({"no": e}), |v| json!({"ok": v}));
        d.same(|| format!("{}", row[0]), &want, &got);
    }
    for row in list(&g["字"]) {
        let got = decode(&unhex(s(&row[0]))).map_or_else(|e| json!({"no": e}), |v| json!({"ok": v}));
        d.same(|| format!("字 {}", row[0]), &row[1], &got);
    }
    d.end("土8 JSON");
}

#[derive(Default)]
struct Hand {
    left: Option<Vec<String>>,
    hold: bool,
    kept: Option<Vec<String>>,
    writing: Vec<String>,
    stopped: u64,
}

struct Pc {
    desk: Arc<Desk>,
    hand: Arc<Mutex<Hand>>,
    watcher: Option<Arc<Watcher>>,
}

fn names(v: &J) -> Option<Vec<String>> {
    v.as_array().map(|a| a.iter().map(|x| s(x).to_string()).collect())
}

fn told(r: Result<String, Refused>) -> J {
    r.map_or_else(|r| json!([false, r.message, r.reason]), |m| json!([true, m, ""]))
}

fn hooks(pc: &Pc, row: &J) -> Hooks {
    let hand = pc.hand.clone();
    let get = |f: fn(&Hand) -> Option<Vec<String>>| -> Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync> {
        let hand = hand.clone();
        Arc::new(move || f(&hand.lock().unwrap()))
    };
    let (stop, hold) = (hand.clone(), hand.clone());
    let leave = names(&row["leave"]);
    let keeps = hand.lock().unwrap().kept.is_some();
    Hooks {
        hold: Some(Arc::new(move || Some(hold.lock().unwrap().hold))),
        before_force: keeps.then(|| get(|h| h.kept.clone())),
        writing: Some(get(|h| Some(h.writing.clone()))),
        on_leave: leave.map(|l| -> Arc<dyn Fn() -> Option<Vec<String>> + Send + Sync> { Arc::new(move || Some(l.clone())) }),
        extra_sec: row["extra"].as_f64().unwrap(),
        flush: row["flush"] == true,
        ..Hooks::new(Arc::new(move || stop.lock().unwrap().stopped += 1), get(|h| h.left.clone()), if row["hosted"] == true { "desktop" } else { "browser" })
    }
}

#[test]
fn 管理者以外停止() {
    let (g, mut d) = (golden("土8_停止.json"), Diff::default());
    for (n, scene) in list(&g["場面"]).iter().enumerate() {
        let root = Temp::new("biz_stop");
        let at = |t: &str| t.replace("<場所>", &root.0.display().to_string().replace('\\', "/"));
        std::fs::create_dir_all(root.0.join("共有")).unwrap();
        for (name, body) in scene["files"].as_object().unwrap() {
            let path = root.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, at(s(body))).unwrap();
        }
        let now = Arc::new(Mutex::new((0.0, 0.0)));
        let count = Arc::new(Mutex::new(0));
        let said = Arc::new(Mutex::new(Vec::<J>::new()));
        let mut pcs: Vec<Pc> = list(&scene["desks"]).iter().map(|row| {
            let env: BTreeMap<String, String> = row["env"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), at(s(v)))).collect();
            let setup = Setup {
                app: s(&row["app"]).into(), app_id: s(&row["app_id"]).into(), version: "9.9".into(), local_root: Some(at(s(&row["local"])).into()), bundle: Some(root.0.join("一式")),
                hosted: row["hosted"] == true, default_shared: "無い所".into(), root: None, log: "stop", env: Arc::new(move |k| env.get(k).cloned()), pid: row["pid"].as_u64().unwrap() as u32,
            };
            let (wall, awake, count) = (now.clone(), now.clone(), count.clone());
            let clock = Clock { wall: Arc::new(move || wall.lock().unwrap().0), awake: Arc::new(move || awake.lock().unwrap().1) };
            let times = Times { read_again: vec![], settle: 0.0, ..Times::read("") };
            let fresh = move || { let mut c = count.lock().unwrap(); *c += 1; format!("番号{c}") };
            Pc { desk: Desk::with(setup, times, clock, Arc::new(fresh)), hand: Arc::new(Mutex::new(Hand { left: Some(vec![]), ..Hand::default() })), watcher: None }
        }).collect();
        let request = root.0.join("共有/日報複合ツール_管理者以外停止/お願い.json");
        let mut before = tree(&root.0);
        for (k, step) in list(&scene["steps"]).iter().enumerate() {
            let (i, act, arg) = (step["desk"].as_u64().unwrap() as usize, s(&step["act"]), &step["arg"]);
            *now.lock().unwrap() = (step["now"][0].as_f64().unwrap(), step["now"][1].as_f64().unwrap());
            let sink = said.clone();
            let keep = move |_: &str, level: Level, text: &str| {
                if level != Level::Debug {
                    sink.lock().unwrap().push(json!([level.name().to_lowercase(), text]));
                }
            };
            let pc = &mut pcs[i];
            let text = |v: &J| s(v).to_string();
            let yes = |n: usize| arg[n] == true;
            let got = log::with(Arc::new(keep), || match act {
                "残り" => {
                    let mut h = pc.hand.lock().unwrap();
                    (h.left, h.hold, h.writing) = (names(&arg["left"]), arg["hold"] == true, names(&arg["writing"]).unwrap());
                    if pc.watcher.is_none() {
                        h.kept = names(&arg["kept"]);
                    }
                    J::Null
                }
                "手で" => {
                    let (share, aside) = (root.0.join("共有"), root.0.join("隠す"));
                    match arg.as_str() {
                        None => drop(std::fs::remove_file(&request)),
                        Some("無い共有") if share.is_dir() => std::fs::rename(&share, &aside).unwrap(),
                        Some("無い共有") => std::fs::rename(&aside, &share).unwrap(),
                        Some(body) if share.is_dir() => {
                            std::fs::create_dir_all(request.parent().unwrap()).unwrap();
                            std::fs::write(&request, body).unwrap();
                        }
                        _ => {}
                    }
                    J::Null
                }
                "watch" => {
                    let w = Watcher::new(&pc.desk, hooks(pc, &scene["desks"][i]));
                    pc.desk.put_watcher(Some(w.clone()));
                    pc.watcher = Some(w);
                    J::Null
                }
                "tick" => { pc.watcher.as_ref().unwrap().tick(); J::Null }
                "issue" => told(pc.desk.issue(yes(0), yes(1), s(&arg[2]))),
                "clear" => told(pc.desk.clear(yes(0), yes(1))),
                "overview" => pc.desk.overview(*arg == true).to_json(),
                "startup" => json!(pc.desk.startup_block()),
                "stop_refusal" => json!(pc.desk.stop_refusal()),
                "screen" => { pc.desk.screen_report(s(&arg[0]), &arg[1]); json!(pc.desk.screen_left()) }
                "query" => pc.desk.from_query(|k| arg.get(k).map(text)),
                "leave" => { pc.desk.leave(); pc.watcher = None; J::Null }
                "restore" => { pc.desk.restore_keeps().iter().for_each(|n| pc.desk.user_note(n)); J::Null }
                "hosted" => {
                    let ((pending, mut items), mut writing) = (pc.desk.hosted_left(s(arg)), pc.desk.hosted_writing(s(arg)));
                    items.sort();
                    writing.sort();
                    json!([pending, items, writing, pc.desk.hosted_keep_failed(s(arg))])
                }
                "force" => json!(pc.desk.keep_for_force()),
                "hurry" => { pc.watcher.as_ref().unwrap().hurry(); J::Null }
                "spare" => { pc.desk.spare(s(arg)); J::Null }
                _ => J::Null,
            });
            let after = tree(&root.0);
            let all: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
            let files: BTreeMap<&String, &J> = all.into_iter().filter(|k| before.get(*k) != after.get(*k)).map(|k| (k, after.get(k).unwrap_or(&J::Null))).collect();
            let state = pc.watcher.as_ref().map(|w| { let (s, t) = w.state(); json!([s.name(), t]) });
            let rust = json!({"got": got, "state": state, "screen": pc.watcher.as_ref().and_then(|w| w.screen_state()), "stopped": pc.hand.lock().unwrap().stopped,
                              "files": files, "log": std::mem::take(&mut *said.lock().unwrap())});
            let python = json!({"got": step["got"], "state": step["state"], "screen": step["screen"], "stopped": step["stopped"], "files": step["files"], "log": step["log"]});
            let (mut python, mut rust) = (no_place(&python, &root.0), no_place(&rust, &root.0));
            if cfg!(windows) && act == "overview" {
                // ファイル名の並びは、Windows では大文字と小文字を分けない(Python も同じ)。見本は Linux で作ったので、並びだけをそろえて比べる
                for side in [&mut python, &mut rust] {
                    side["got"]["pcs"].as_array_mut().unwrap().sort_by_key(J::to_string);
                }
            }
            d.same(|| format!("場面{n} 手{k} {i} {act} {arg}"), &python, &rust);
            before = after;
        }
    }
    d.end("土8 停止");
}
