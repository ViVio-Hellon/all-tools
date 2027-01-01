//! 日8 保存のあとの流れ(控え・負荷係数・集計・集計CSV・ライン速報・2つ目の出力先)が、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use alltools_biz::access_bridge::Done;
use alltools_biz::log;
use alltools_biz::nippou::conf::Conf;
use alltools_biz::nippou::desk::{Copies, Desk, Hooks, Moved, Now};
use alltools_biz::nippou::entry::around::Anchor;
use alltools_biz::nippou::entry::checks;
use alltools_biz::nippou::entry::screen::Recall;
use alltools_biz::nippou::progress::Step;
use alltools_biz::nippou::rights::Rights;
use alltools_biz::nippou::send::roll_lines;
use alltools_biz::nippou::store::{raw, Key, PageKey, Store};
use alltools_biz::nippou::work::Work;
use alltools_biz::source_db::Copier;
use base64::Engine;
use common::*;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

/// DB の表ぜんぶ(見本の `hand_rows` と同じ形)
fn dump(path: &Path) -> J {
    if !path.exists() || std::fs::read(path).unwrap().starts_with(b"broken") {
        return json!({});
    }
    let conn = Connection::open(path).unwrap();
    let tables: Vec<(String, String)> = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table' AND name<>'sqlite_sequence'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    tables.into_iter().map(|(name, _)| {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")).unwrap();
        let width = st.column_count();
        let mut rows: Vec<Vec<J>> = st.query_map([], |r| (0..width).map(|i| Ok(enc(&raw(r.get_ref(i)?)))).collect()).unwrap().map(Result::unwrap).collect();
        if name == "backup_pending" {
            rows.iter_mut().for_each(|r| r[4] = json!(s(&r[4]).split('#').next()));
        }
        if name == "T_共有保存履歴" || name == "push_history" {
            rows.iter_mut().for_each(|r| r[0] = json!("番号"));
        }
        (name, json!(rows))
    }).collect::<Map<_, _>>().into()
}

fn page_key(v: &J) -> PageKey {
    (s(&v[0]).into(), s(&v[1]).into(), s(&v[2]).into(), v[3].as_i64().unwrap())
}
fn key(v: &J) -> Key {
    (s(&v[0]).into(), s(&v[1]).into(), s(&v[2]).into())
}
fn moved(m: &Moved) -> J {
    json!({"written": m.written, "removed": m.removed, "pulled": m.pulled, "pending": m.pending, "error": m.error, "message": m.message(), "adopted": m.adopted, "shifts": m.shifts})
}
/// OS が断った文は、Windows と Linux で番号と言葉が違う
fn calm(v: &J) -> J {
    static WHY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(Errno|WinError) \d+\] [^:]*:").unwrap());
    serde_json::from_str(&WHY.replace_all(&v.to_string(), "[断り]:")).unwrap()
}

fn block(root: &Path, at: &str) {
    let path = root.join(at);
    let aside = path.with_file_name(format!("{}よけ", path.file_name().unwrap().to_string_lossy()));
    if path.is_file() {
        std::fs::remove_file(&path).unwrap();
        if aside.exists() {
            std::fs::rename(aside, path).unwrap();
        }
        return;
    }
    if path.exists() {
        std::fs::rename(&path, aside).unwrap();
    }
    let up = path.parent().unwrap();
    if !up.is_file() {
        std::fs::create_dir_all(up).unwrap();
        std::fs::write(path, "x").unwrap();
    }
}

fn placed_files(root: &Path) -> BTreeMap<String, J> {
    let mut out: BTreeMap<String, J> = files(root, &["出力1", "出力2", "速報", "月"]).as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, _) in files(root, &["控え"]).as_object().unwrap() {
        out.insert(k.clone(), J::Null);
    }
    out.retain(|k, _| !k.ends_with(".sqlite3") && !k.ends_with("-journal"));
    for name in [1, 2].map(|i| format!("PC{i}/runtime/overdue_errors.json")).into_iter().filter(|n| root.join(n).exists()) {
        out.insert(name, J::Null);
    }
    for (k, v) in &mut out {
        if k.ends_with(".json") {
            *v = placed(&json!(String::from_utf8_lossy(&std::fs::read(root.join(k)).unwrap())), root);
        }
    }
    out
}

/// 1つの操作
fn act(desk: &Desk, root: &Path, backups: &BTreeMap<&str, PathBuf>, x: &J) -> J {
    let line = x["line"].as_str().unwrap_or("");
    let keys = |name: &str| list(&x[name]).iter().map(key).collect::<Vec<_>>();
    match s(&x["act"]) {
        "保存" => {
            let given = plain(&x["given"]);
            said(desk.save_page(&given, given["by_screen"] == true), |g| json!([g["saved_at"], g["dirty"], g["test"]]))
        }
        "消す" => said(desk.delete_page(&page_key(&x["key"])), |g| json!(g)),
        "直す" => said(desk.settle(&keys("shifts"), x["factors"] == true), |g| json!(g)),
        "写す" => said(desk.flush(x["force"] == true, None), |m| moved(&m)),
        "取り込む" => said(desk.pull(line), |m| moved(&m)),
        "ときどき" => said(desk.pull_if_due(line), |m| m.map_or(J::Null, |m| moved(&m))),
        "呼び出す" => said(desk.import_shift(&key(&x["key"])), |m| moved(&m)),
        "見る" => {
            desk.look_around(&key(&x["key"]));
            enc_all(&desk.others_told())
        }
        "払う" => said(desk.retry_owed(), |g| json!(g)),
        "送った" => {
            let keys: Vec<PageKey> = list(&x["keys"]).iter().map(page_key).collect();
            desk.mark_synced(&keys).unwrap();
            said(desk.second_after_push(&keys), |o| json!([o.json(), o.text("集計CSV"), o.ok()]))
        }
        "そろえる" | "作り直す" => {
            let day = |i: usize| s(&x["span"][i]).parse().unwrap();
            if x["act"] == "そろえる" { said(desk.fill_missing(day(0), day(1), x["line"].as_str()), |n| json!(n)) } else { said(desk.rebuild(day(0), day(1), x["line"].as_str()), |g| g) }
        }
        "打つ" => {
            desk.note_editing(&page_key(&x["key"]));
            J::Null
        }
        "様子" if !x["line"].is_null() => {
            let aside = desk.written_aside().into_iter().map(|(k, at)| json!([k, f(at)]));
            let mut aside: Vec<J> = aside.collect();
            aside.sort_by_key(|v| page_key(&v[0]));
            json!([desk.backup_status(), desk.backup_lines(), said(desk.backup_shifts(line, 60), |g| json!(g)), desk.owed().unwrap(), desk.output_dir_of(line), aside])
        }
        "ふさぐ" => {
            block(root, s(&x["path"]));
            J::Null
        }
        "控えなし" => {
            let (place, aside) = (root.join("控え"), root.join("控えよけ"));
            if aside.exists() { std::fs::rename(aside, place) } else { std::fs::rename(place, aside) }.unwrap();
            J::Null
        }
        "こわす" => {
            let path = &backups[line];
            if path.is_file() {
                if std::fs::read(path).unwrap().starts_with(b"broken") { std::fs::remove_file(path).unwrap() } else { std::fs::write(path, b"broken".repeat(800)).unwrap() }
            }
            J::Null
        }
        _ => send_act(desk, root, x),
    }
}

/// 共有へ送る流れの、1つの操作
fn send_act(desk: &Desk, root: &Path, x: &J) -> J {
    let keys = |name: &str| list(&x[name]).iter().map(key).collect::<Vec<_>>();
    let store = || Store::open(&desk.conf.sqlite_path()).unwrap();
    let rolls = |all: &[(J, Option<Copies>)]| all.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>();
    match s(&x["act"]) {
        "送る" => {
            let shift = key(&x["shift"]);
            let work = || -> Result<J, String> {
                let pressed = if s(&x["auto"]).is_empty() { desk.pressed_now(&shift, s(&x["via"]), s(&x["by"]))? } else { desk.pressed_auto(&shift, s(&x["auto"])) };
                let _watching = desk.jobs.watch("push");
                desk.jobs.step(Step { phase: "send", ..Step::default() });
                if x["stop"] == true {
                    desk.jobs.request_stop();
                }
                let keys = (!x["keys"].is_null()).then(|| keys("keys"));
                let got = desk.send(keys.as_deref())?;
                let done = desk.after_push(&got, Some(&|| desk.record_push(&pressed, &got, &shift).map(|_| ())));
                let (texts, monthly) = done.roll_lines();
                let failed: Vec<J> = got.failed.iter().map(|f| json!([f.key, f.error, f.message])).collect();
                Ok(json!({"送った": [got.succeeded, failed, got.warning, got.summaries, got.stopped, got.notices], "あと": [done.lines(), done.second.json(), texts, monthly.json(), rolls(&done.rolls)], "進み": desk.jobs.json()}))
            };
            said(work(), |g| g)
        }
        "月" if x["month"].is_null() => {
            let all = desk.catch_up_months(x["hold"] == true);
            let (texts, monthly) = roll_lines(&all);
            said(Ok::<_, String>(json!([texts, monthly.json(), rolls(&all)])), |g| g)
        }
        "月" => said(desk.redo_month([x["month"][0].as_i64().unwrap(), x["month"][1].as_i64().unwrap()]), |(r, extra)| json!([r, extra.json()])),
        "止めた" => {
            let work = || -> Result<J, String> {
                let codes: std::collections::BTreeSet<String> = ["0", "1"].map(String::from).into();
                let reports = keys("keys").into_iter().map(|key| checks::run(&store(), &checks::Ask { key, codes: codes.clone(), admin: false, skip: false, screen: None })).collect::<Result<Vec<_>, _>>()?;
                let rows = Mutex::new(Vec::new());
                let pressed = desk.pressed_now(&key(&x["shift"]), "", "");
                desk.keep_history(&|| desk.record_blocked(&pressed.clone()?, &reports).map(|made| *rows.lock().unwrap() = made));
                let mut rows = rows.into_inner().unwrap();
                rows.iter_mut().for_each(|r| r["id"] = json!("番号"));
                Ok(json!(rows))
            };
            said(work(), |g| g)
        }
        "印" => said(desk.push_mark(&key(&x["shift"])), |g| g),
        "読む" => json!([store().time_waiting().unwrap(), store().unshared_history().unwrap().len()]),
        "後から" => {
            let k = page_key(&x["key"]);
            Connection::open(desk.conf.sqlite_path()).unwrap().execute("INSERT OR REPLACE INTO backfill (report_date, line, shift, page, opened_at, terminal, note) VALUES (?,?,?,?,'2026-08-03T07:08:09','PC-9',?)", rusqlite::params![k.0, k.1, k.2, k.3, s(&x["note"])]).unwrap();
            J::Null
        }
        "直の時間" => {
            let row: Vec<String> = list(&x["row"]).iter().map(|v| v.as_str().map_or_else(|| v.to_string(), String::from)).collect();
            Connection::open(desk.conf.sqlite_path()).unwrap().execute("INSERT OR REPLACE INTO shift_config VALUES (?,?,?,?,?,?,?)", rusqlite::params_from_iter(row)).unwrap();
            J::Null
        }
        "共有こわす" => {
            let path = root.join(s(&x["path"]));
            if path.is_file() {
                if std::fs::read(&path).unwrap().starts_with(b"broken") { std::fs::remove_file(path).unwrap() } else { std::fs::write(path, b"broken".repeat(800)).unwrap() }
            }
            J::Null
        }
        _ => close_act(desk, x),
    }
}

/// この操作のときの、画面の状態
fn work_of(desk: &Desk, v: &J) -> Work {
    let (a, r, t) = (&v["anchor"], &v["recall"], |v: &J| s(v).to_string());
    let mut work = Work::from_settings(&desk.conf);
    (work.line, work.admin) = (t(&v["line"]), v["admin"] == true);
    work.anchor = Anchor { active: a["active"] == true, date: t(&a["report_date"]), line: t(&a["line"]), shift: t(&a["shift"]), started_at: t(&a["started_at"]) };
    work.recall = Recall { active: r["active"] == true, date: t(&r["report_date"]), line: t(&r["line"]), shift: t(&r["shift"]), page: r["page"].as_i64().unwrap(), was_current: r["was_current"] == true };
    work
}

/// 直の終わりの流れの、1つの操作
fn close_act(desk: &Desk, x: &J) -> J {
    let rights = Rights::default();
    let current = |work: &Work| work.current_key(&Store::open(&desk.conf.sqlite_path()).unwrap().shift_rows().unwrap(), desk.now().at);
    match s(&x["act"]) {
        "閉じる" => said(desk.close(&work_of(desk, &x["ctx"]), &rights), |c| json!([c.body, c.pressed, c.queued as i64])),
        "引き継ぐ" => {
            let work = work_of(desk, &x["ctx"]);
            said(desk.take_over(&current(&work), s(&x["worker"]), work.editor(&rights)), |g| g.json())
        }
        "止まり" => {
            let work = work_of(desk, &x["ctx"]);
            said(desk.gate(&current(&work), work.editor(&rights), x["read_only"] == true), |g| g.json())
        }
        "頼む" => said(desk.ask_rebuild(s(&x["span"][0]).parse().unwrap(), s(&x["span"][1]).parse().unwrap(), s(&x["by"])), |g| g),
        "様子" => said(Ok::<_, String>(desk.rebuild_told()), |g| g),
        other => panic!("{other}"),
    }
}

/// 同じ記録が続いたら1つにする。1枚だけの束が送れなかったとき、Python は同じ1枚をもう一度送って同じ記録を2つ残す(exe は1度で断る)
fn once(logs: &J) -> J {
    let mut out: Vec<J> = list(logs).to_vec();
    out.dedup();
    json!(out)
}

#[test]
fn 保存のあとの流れが全件同じ() {
    run("日8_流れ.json");
}

#[test]
fn 共有へ送る流れが全件同じ() {
    run("日8_送信.json");
}

#[test]
fn 直の終わりの流れが全件同じ() {
    run("日8_締め.json");
}

fn run(name: &str) {
    let (g, mut d) = (golden(name), Diff::default());
    for (n, scene) in list(&g["場面"]).iter().enumerate() {
        let root = Temp::new("biz_flow");
        let refs = root.0.join("家").join("NippouGwRef");
        std::fs::create_dir_all(&refs).unwrap();
        std::fs::create_dir(root.0.join("控え")).unwrap();
        make_db(&refs.join("伝送用ファイル.sqlite3"), &scene["masters"][0]);
        make_db(&refs.join("梱包資材マスタ.sqlite3"), &scene["masters"][1]);
        let shared = ["日報データ", "標準作業時間"].map(|n| (n, root.0.join("共有").join(format!("{n}.sqlite3"))));
        if let Some(file) = scene.get("file") {
            std::fs::create_dir(root.0.join("共有")).unwrap();
            if let Some(file) = file.as_str() {
                let mut data = Vec::new();
                flate2::read::ZlibDecoder::new(&base64::engine::general_purpose::STANDARD.decode(file).unwrap()[..]).read_to_end(&mut data).unwrap();
                std::fs::write(root.0.join("共有/日報.accdb"), data).unwrap();
            }
        }
        let now = Arc::new(Mutex::new((Now::default(), false)));
        let copier = Arc::new(Copier::new(&root.0.join("写し")));
        let hands: Vec<PathBuf> = [1, 2].iter().map(|i| root.0.join(format!("PC{i}/data/nippou_local.sqlite3"))).collect();
        // Access へ送る台本の、答え方と、受けた台本
        let (says, scripts) = (Arc::new(Mutex::new(Vec::<J>::new())), Arc::new(Mutex::new(Vec::<String>::new())));
        let desks: Vec<Desk> = [1, 2].iter().map(|i| {
            let local = root.0.join(format!("PC{i}"));
            std::fs::create_dir_all(local.join("runtime")).unwrap();
            let mut conf = scene["confs"][i - 1].clone();
            for v in conf.as_object_mut().unwrap().values_mut() {
                *v = json!(s(v).replace("<場所>", &root.0.display().to_string()));
            }
            std::fs::write(local.join("runtime/user_config.json"), conf.to_string()).unwrap();
            Store::make(&hands[i - 1]).map_err(|e| e.to_string()).unwrap();
            let (at, mode) = (now.clone(), now.clone());
            let (says, scripts) = (says.clone(), scripts.clone());
            let mut desk = Desk::new(Arc::new(Conf::new(&root.0.join("アプリ"), &local, &root.0.join("家"), Arc::new(|_| None))), copier.clone(), &format!("PC-{i}"),
                      Hooks { now: Box::new(move || at.lock().unwrap().0), testing: Box::new(move || mode.lock().unwrap().1) });
            desk.execute = Box::new(move |script, _| {
                let (says, mut scripts) = (says.lock().unwrap(), scripts.lock().unwrap());
                scripts.push(std::fs::read_to_string(script).unwrap().replace("\r\n", "\n"));
                Ok(Done { stdout: s(&says[(scripts.len() - 1) % says.len()]).into(), ..Done::default() })
            });
            desk
        }).collect();
        let backups: BTreeMap<&str, PathBuf> = ["機側", "HVC", "AIM"].into_iter().map(|l| (l, root.0.join("控え/LocalBackup").join(l).join("日報入力データ.sqlite3"))).collect();
        let places: Vec<(&str, &PathBuf)> = [("PC1", &hands[0]), ("PC2", &hands[1])].into_iter().chain(backups.iter().map(|(k, v)| (*k, v))).chain(shared.iter().map(|(k, v)| (*k, v))).collect();
        let mut want: BTreeMap<&str, J> = places.iter().map(|(name, path)| (*name, dump(path))).collect();
        let mut files = BTreeMap::new();
        for (i, x) in list(&scene["steps"]).iter().enumerate() {
            let mono = x["mono"].as_f64().unwrap();
            *now.lock().unwrap() = (Now { at: s(&x["now"]).parse().unwrap(), mono, awake: mono }, x["mode"] == true);
            *says.lock().unwrap() = x["says"].as_array().cloned().unwrap_or_default();
            scripts.lock().unwrap().clear();
            let heard = Arc::new(Mutex::new(Vec::new()));
            let sink = heard.clone();
            let pc = x["pc"].as_u64().unwrap() as usize;
            let told = log::with(Arc::new(move |name, level, text| sink.lock().unwrap().push(json!([name, level.name(), text.lines().next().unwrap_or("")]))),
                                 || act(&desks[pc - 1], &root.0, &backups, x));
            let at = || format!("場面{n} {i} PC-{pc} {} {}", s(&x["act"]), json!([x["key"], x["line"], x["shifts"], x["keys"]]));
            d.same(at, &calm(&x["told"]), &calm(&placed(&told, &root.0)));
            let quiet = ["nippou.access_bridge.importer", "nippou.services.agg_exclude"];
            // 除いた人の名前を出さないよう、「集計から除きました」は枚数だけにしてある(Python は別の名前で、わけまで残す)
            let heard: Vec<J> = heard.lock().unwrap().iter().filter(|l| l[1] != "DEBUG" && !quiet.contains(&s(&l[0])) && !s(&l[2]).starts_with("集計から除きました")).cloned().collect();
            d.same(|| at() + " 記録", &once(&calm(&x["logs"])), &once(&calm(&placed(&json!(heard), &root.0))));
            if !x["scripts"].is_null() {
                d.same(|| at() + " 台本", &x["scripts"], &placed(&json!(*scripts.lock().unwrap()), &root.0));
            }
            for (name, path) in &places {
                // 見本にあるのは、変わった表だけ
                for (table, rows) in x["db"][*name].as_object().into_iter().flatten() {
                    let rows = if rows[0].is_string() { &rows[2] } else { rows };
                    want.get_mut(name).unwrap()[table] = rows.clone();
                }
                if x["act"] == "こわす" && backups.get(x["line"].as_str().unwrap_or("")) == Some(path) || x["act"] == "共有こわす" && root.0.join(s(&x["path"])) == **path {
                    want.insert(name, json!({}));
                }
                let found = if x["act"] == "控えなし" || root.0.join("控えよけ").exists() && !name.starts_with("PC") { want[name].clone() } else { dump(path) };
                d.same(|| at() + " " + name, &calm(&want[name]), &calm(&placed(&found, &root.0)));
            }
            let found = placed_files(&root.0);
            let changed: BTreeMap<&String, J> = found.keys().chain(files.keys()).filter(|k| found.get(*k) != files.get(*k)).map(|k| (k, found.get(k).cloned().unwrap_or(J::Null))).collect();
            d.same(|| at() + " ファイル", &x["files"], &json!(changed));
            files = found;
        }
    }
    d.end(name);
}
