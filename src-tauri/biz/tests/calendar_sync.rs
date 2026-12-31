//! 暦2 カレンダー: 登録・削除・履歴・共有との同期が、Python と同じ答えを出し、同じ中身を残すか
#![allow(non_snake_case)]
mod common;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use alltools_biz::calendar::importer::{import_members_csv, import_source, import_table};
use alltools_biz::calendar::local::Host;
use alltools_biz::calendar::sources::Places;
use alltools_biz::calendar::{terminals, Boot, Business, Facts};
use alltools_biz::log::Level;
use alltools_biz::pyjson::dumps;
use alltools_biz::pytime::strptime;
use chrono::{Local, NaiveDate, TimeDelta};
use common::*;
use serde_json::{json, Value as J};

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 9).unwrap()
}

/// Python の代わり。ログの書き先だけを答える(見本の `where` と同じ決まり)
struct Logs(PathBuf);
impl Host for Logs {
    fn record(&self, _: &str, _: Level, _: &str, _: &str) {}
    fn logs(&self, _: bool) -> Result<J, String> {
        let conf: J = std::fs::read_to_string(self.0.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let text = conf["ログフォルダ"].as_str().unwrap_or("").to_string();
        let (own, bad) = (self.0.join("logs"), text.contains("書けない"));
        let folder = if bad || text.is_empty() { own.clone() } else { self.0.parent().unwrap().join(&text).join(self.0.file_name().unwrap()) };
        Ok(json!({"setting": text, "default": own, "folder": folder, "file": folder.join("x.log"), "fallback_reason": if bad { "書けません" } else { "" }, "keep_days": 30}))
    }
}

fn change(path: &Path, more: &J) {
    let mut now: J = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for (k, v) in more.as_object().unwrap() {
        now[k] = v.clone();
    }
    std::fs::write(path, dumps(&now)).unwrap();
}

/// 実行のたびに変わる値を、見本と同じ決まった字に替える
struct Steady {
    root: PathBuf,
    ids: RefCell<HashMap<String, String>>,
}

impl Steady {
    fn text(&self, given: &str) -> String {
        let (mut out, mut rest) = (String::new(), given);
        while let Some(c) = rest.chars().next() {
            if rest.starts_with("pbkdf2$") {
                out += "<撹拌した値>";
                rest = &rest[rest.find(['"', ' ', '\n']).unwrap_or(rest.len())..];
                continue;
            }
            let hex = rest.bytes().take_while(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')).count();
            if hex == 32 {
                let mut ids = self.ids.borrow_mut();
                let n = ids.len() + 1;
                out += ids.entry(rest[..32].into()).or_insert_with(|| format!("<送信{n}>"));
                rest = &rest[32..];
                continue;
            }
            let found = [(19, "%Y/%m/%d %H:%M:%S"), (16, "%Y/%m/%d %H:%M")].into_iter().find_map(|(n, form)| {
                let part = rest.get(..n)?;
                Some((n, strptime(&part.replace('-', "/").replace('T', " "), form)?))
            });
            if let Some((n, at)) = found {
                let old = Local::now().naive_local() - at;
                if old > TimeDelta::minutes(-1) && old < TimeDelta::hours(1) {
                    out += "<いま>";
                    rest = &rest[n..];
                    continue;
                }
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }

    fn json(&self, v: &J) -> J {
        match v {
            J::String(t) => no_place(&json!(self.text(t)), &self.root),
            J::Array(a) => a.iter().map(|x| self.json(x)).collect(),
            J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), self.json(x))).collect()),
            other => other.clone(),
        }
    }
}

fn dump(path: &Path, queries: &J) -> Vec<J> {
    if !path.is_file() {
        return Vec::new();
    }
    let conn = rusqlite::Connection::open(path).unwrap();
    list(queries).iter().map(|sql| {
        let Ok(mut found) = conn.prepare(s(sql)) else { return J::Null };
        let names: Vec<J> = found.column_names().into_iter().map(|n| json!(n)).collect();
        let n = names.len();
        let rows: Vec<J> = found.query_map([], |r| (0..n).map(|i| Ok(match r.get_ref(i)? {
            rusqlite::types::ValueRef::Null => J::Null,
            rusqlite::types::ValueRef::Integer(v) => json!(v),
            rusqlite::types::ValueRef::Real(v) => f(v),
            rusqlite::types::ValueRef::Text(t) => json!(std::str::from_utf8(t).unwrap()),
            rusqlite::types::ValueRef::Blob(b) => json!({"b": hex(b)}),
        })).collect()).unwrap().map(Result::unwrap).collect();
        std::iter::once(J::Array(names)).chain(rows).collect()
    }).collect()
}

fn unpercent(t: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = t.split_once('?').unwrap_or((t, ""));
    (path.into(), query.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect())
}

struct Terminal {
    home: PathBuf,
    business: Business,
}

impl Terminal {
    fn new(root: &Path, name: &str, conf: &J, admin: &str) -> Self {
        let home = root.join(name);
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("settings.json"), dumps(conf)).unwrap();
        let text = |p: PathBuf| p.display().to_string();
        let boot = Boot {
            homes: vec![home.clone()],
            backups: vec![home.join("backup")],
            places: Places { app_dir: root.into(), home: root.into(), ..Places::default() },
            login: "User1".into(),
            pc: name.into(),
            operator: "<だれ>".into(),
            version: "VER9.9.9".into(),
            facts: Facts {
                version: "9.9.9".into(), display_name: "見本カレンダー".into(), problems: vec!["版の書き方が違います".into()], app_root: text(root.into()), data_home: text(home.clone()),
                settings_file: text(home.join("settings.json")), sqlite_file: text(home.join("calendar.db")), backup: text(home.join("backup")), logs: text(home.join("logs")),
                local_root: text(home.clone()), config_file: text(root.join("config").join("app.json")), dist: root.join("配布設定"), dist_where: String::new(),
                dist_whole: Some(root.join("まとめ").join("日報複合ツール.json")), admin: admin.into(), admin_given: false,
            },
        };
        let business = Business::with_host(boot, Arc::new(Logs(home.clone())), true);
        Self { home, business }
    }

    fn step(&self, root: &Path, step: &J) -> J {
        let b = &self.business;
        let ask = |what: &str, given: J| b.ask(what, &given, today()).unwrap();
        let conn = b.local.connect().unwrap();
        let place = |v: &J| root.join(s(v));
        match s(&step[0]) {
            "get" => {
                let (path, query) = unpercent(s(&step[1]));
                b.read(&path, &query, today()).map_or(J::Null, |(status, body)| json!([status, body]))
            }
            "post" => {
                let mut body = step[2].clone();
                for v in body.as_object_mut().into_iter().flat_map(|o| o.values_mut()) {
                    if let J::String(t) = v {
                        *t = t.replace("<場所>", &root.display().to_string());
                    }
                }
                let got = ask(s(&step[1]), json!({"body": body}));
                json!([got["status"], got["body"]])
            }
            "sync" => json!(b.service.run_now(step[1] == true, Duration::from_secs(5))),
            "sql" => {
                let path = if step[1] == "local" { self.home.join("calendar.db") } else { root.join(s(&step[1])) };
                make_db(&path, &step[2]);
                J::Null
            }
            "move" => {
                std::fs::rename(root.join(s(&step[1])), root.join(s(&step[2]))).unwrap();
                J::Null
            }
            "conf" => {
                change(&self.home.join("settings.json"), &step[1]);
                b.service.reload();
                J::Null
            }
            "start" => ask("start", J::Null),
            "file" => {
                let path = place(&step[1]);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, unhex(s(&step[2]))).unwrap();
                J::Null
            }
            "exit" => ask("before_exit", json!({"wait": 5})),
            "publish" => json!(terminals::publish(&b.local, &conn)),
            "import" => said(import_source(&conn, &place(&step[1]), step[2] == true), |t| json!(t)),
            "import_table" => said(import_table(&conn, &place(&step[1]), s(&step[2])), |n| json!(n)),
            "import_csv" => {
                std::fs::write(root.join("名簿.csv"), unhex(s(&step[1]))).unwrap();
                said(import_members_csv(&conn, &root.join("名簿.csv")), |n| json!(n))
            }
            other => panic!("知らない手順: {other}"),
        }
    }
}

/// 設定ファイル・配布設定・控えの数・カレンダーマスタの中身(見本の `left_more` と同じ)
fn left_more(root: &Path, home: &Path, now: usize, steady: &Steady, view: &J) -> Vec<(String, J)> {
    // 文字のファイルの改行は、Windows では Python も CRLF で書く(見本は Linux で作った)
    let text = |p: PathBuf| std::fs::read(p).ok().map_or(J::Null, |b| steady.json(&json!(String::from_utf8(b).unwrap().replace("\r\n", "\n"))));
    let count = |p: PathBuf| -> Vec<J> {
        let mut names: Vec<String> = std::fs::read_dir(p).into_iter().flatten().map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            let mut out = String::new();
            let mut rest = name.as_str();
            while let Some(c) = rest.chars().next() {
                let n = rest.bytes().take_while(u8::is_ascii_digit).count();
                if n >= 6 {
                    out += "<時刻>";
                } else {
                    out += &rest[..n.max(c.len_utf8())];
                }
                rest = &rest[n.max(c.len_utf8())..];
            }
            out
        }).collect();
        names.sort();
        names.into_iter().map(J::from).collect()
    };
    let dist = root.join("配布設定");
    vec![(format!("conf{now}"), text(home.join("settings.json"))), (format!("backup{now}"), count(home.join("backup")).into()),
         ("dist".into(), [vec![text(dist.join("設定.json")), text(dist.join("はじめに読む.txt"))], count(dist)].concat().into()),
         ("view".into(), dump(&root.join("share").join("カレンダーマスタ.sqlite3"), view).iter().map(|t| steady.json(t)).collect())]
}

#[test]
fn 登録から同期までの答えと残る中身が全部同じ() {
    let g = golden("暦2_同期.json");
    let mut d = Diff::default();
    d.same(|| "手元DB の表の文".into(), &g["schema"][0], &json!(include_str!("../src/calendar/store.sql")));
    play(&g, d, "暦2 同期");
}

#[test]
fn 設定とマスタの答えと残る中身が全部同じ() {
    play(&golden("暦3_設定.json"), Diff::default(), "暦3 設定");
}

fn play(g: &J, mut d: Diff, name: &str) {
    for scene in list(&g["scenes"]) {
        let root = Temp::new("biz_calendar_sync");
        let (root, share) = (&root.0, root.0.join("share"));
        if !scene["share"].is_null() {
            std::fs::create_dir(&share).unwrap();
            make_db(&share.join("連絡帳.sqlite3"), &scene["share"]);
            make_db(&share.join("梱包資材マスタ.sqlite3"), &scene["master"]);
        }
        let terms = ["PC-1", "PC-2"].map(|n| Terminal::new(root, n, &scene["conf"], g["admin"].as_str().unwrap_or("x")));
        let steady = Steady { root: root.clone(), ids: RefCell::default() };
        let mut last: HashMap<String, J> = HashMap::new();
        let at = Cell::new(0);
        for step in list(&scene["steps"]) {
            let now = step[0].as_u64().unwrap() as usize;
            let term = &terms[now];
            term.business.local.connect().unwrap();
            let answer = steady.json(&term.step(root, &step[1]));
            let mut left = json!({});
            for (key, path, queries) in [(format!("local{now}"), term.home.join("calendar.db"), &g["dumps"][0]),
                                         ("share".into(), share.join("連絡帳.sqlite3"), &g["dumps"][1]), ("master".into(), share.join("梱包資材マスタ.sqlite3"), &g["dumps"][2])] {
                for (i, table) in dump(&path, queries).iter().enumerate() {
                    let (key, table) = (format!("{key}.{i}"), steady.json(table));
                    if last.get(&key) != Some(&table) {
                        left[&key] = table.clone();
                        last.insert(key, table);
                    }
                }
            }
            if !g["view"].is_null() {
                for (key, seen) in left_more(root, &term.home, now, &steady, &g["view"]) {
                    if last.get(&key) != Some(&seen) {
                        left[&key] = seen.clone();
                        last.insert(key, seen);
                    }
                }
            }
            let what = |part: &str| format!("{} の {}番目 {} の{part}", scene["name"], at.get(), step[1]);
            d.same(|| what("答え"), &step[2], &answer);
            let mut keys: Vec<&String> = step[3].as_object().unwrap().keys().chain(left.as_object().unwrap().keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                d.same(|| what(key), &step[3][key], &left[key]);
            }
            at.set(at.get() + 1);
            if d.bad.len() > 40 {
                break;
            }
        }
        let lines: J = terms.iter().map(|t| t.business.local.conf().get("PCライン").cloned().unwrap_or_default()).collect();
        d.same(|| format!("{} のラインの設定", scene["name"]), &scene["lines"], &lines);
    }
    d.end(name);
}

// ------------------------------------------------------------------ 本当に同時に動かす
fn share_of(root: &Path) -> PathBuf {
    let g = golden("暦2_同期.json");
    let share = root.join("share");
    std::fs::create_dir(&share).unwrap();
    let scene = &list(&g["scenes"])[0];
    make_db(&share.join("連絡帳.sqlite3"), &J::Array(list(&scene["share"])[..2].to_vec()));
    make_db(&share.join("梱包資材マスタ.sqlite3"), &scene["master"]);
    share
}

fn conf() -> J {
    json!({"保存用DBフォルダ": "share", "マスタDBフォルダ": "share", "PCライン": "作業長"})
}

/// 共有に残った登録(日付・区分・内容・人)
fn sent(share: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(share.join("連絡帳.sqlite3")).unwrap();
    let mut found = conn.prepare("SELECT \"日付\" || \"区分\" || \"登録内容\" || \"識別コード\" FROM \"休み管理\" ORDER BY 1").unwrap();
    let out = found.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    out
}

fn post(t: &Terminal, what: &str, body: J) -> u64 {
    t.business.ask(what, &json!({"body": body}), today()).unwrap()["status"].as_u64().unwrap()
}

fn settle(terms: &[Terminal]) {
    for _ in 0..3 {
        for t in terms {
            assert!(t.business.service.run_now(true, std::time::Duration::from_secs(20)));
        }
    }
    for t in terms {
        assert_eq!(t.business.service.unsent(), 0, "{:?}", t.business.service.status());
    }
}

#[test]
fn 二台が同時に書いて途中で共有が消えても1件ずつ届く() {
    let root = Temp::new("biz_calendar_race");
    let share = share_of(&root.0);
    let terms = ["PC-1", "PC-2"].map(|n| Terminal::new(&root.0, n, &conf(), "x"));
    settle(&terms);
    let codes = ["A1", "A2", "B1", "B2", "B3"];
    std::thread::scope(|s| {
        let work: Vec<_> = terms.iter().enumerate().map(|(n, t)| s.spawn(move || {
            for i in 0..20 {
                let date = format!("2026/11/{:02}", i % 28 + 1);
                // 2台が、同じ人・同じ日の休みを取り合う
                assert!(matches!(post(t, "rest", json!({"date": date, "code": codes[i % 5], "shift": "1"})), 200 | 409));
                assert_eq!(post(t, "comment", json!({"date": date, "line": "コイル", "group": "A", "text": format!("{n}の{i}")})), 200);
                t.business.service.run_now(i % 4 == 0, std::time::Duration::from_secs(20));
            }
        })).collect();
        // そのあいだに、共有が何度も見えなくなる
        let away = root.0.join("away");
        while !work.iter().all(|w| w.is_finished()) {
            if std::fs::rename(&share, &away).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(15));
                while std::fs::rename(&away, &share).is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    });
    settle(&terms);
    let got = sent(&share);
    let mut once = got.clone();
    once.dedup();
    assert_eq!(got, once, "同じ登録が2行ある");
    assert_eq!(got.len(), 20 + 40, "{got:?}");
    // 2台の手元も、共有と同じ数になる
    for t in &terms {
        let conn = rusqlite::Connection::open(t.home.join("calendar.db")).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM \"休み管理\"", [], |r| r.get::<_, i64>(0)).unwrap(), 60);
    }
}

#[test]
fn 同じ送信が同時に来ても1件だけ書く() {
    let root = Temp::new("biz_calendar_twice");
    let share = share_of(&root.0);
    let terms = [Terminal::new(&root.0, "PC-1", &conf(), "x")];
    settle(&terms);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for i in 0..10 {
                    let body = json!({"date": "2026/11/10", "line": "コイル", "group": "A", "text": format!("連絡{i}"), "submit_id": format!("送信{i}")});
                    assert_eq!(post(&terms[0], "comment", body), 200);
                }
            });
        }
    });
    settle(&terms);
    assert_eq!(sent(&share).len(), 10);
}

#[test]
fn 裏の同期が登録を送り_止めると止まる() {
    let root = Temp::new("biz_calendar_loop");
    let share = share_of(&root.0);
    let hand = Terminal::new(&root.0, "PC-1", &conf(), "x");
    let business = Business::with_host(hand.business.local.boot.clone(), Arc::new(Logs(hand.home.clone())), false);
    business.ask("start", &J::Null, today()).unwrap();
    let wait = |what: &dyn Fn() -> bool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !what() {
            assert!(std::time::Instant::now() < end, "裏の同期が進みません: {:?}", business.service.status());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    wait(&|| !business.service.status().received_at.is_empty());
    let got = business.ask("comment", &json!({"body": {"date": "2026/11/10", "line": "コイル", "group": "A", "text": "すぐ送る"}}), today()).unwrap();
    assert_eq!(got["status"], 200);
    wait(&|| sent(&share).len() == 1);
    // 終わる前にも送る。共有が無ければ、残した数を覚える
    assert_eq!(business.ask("before_exit", &json!({"wait": 5}), today()).unwrap(), 0);
    business.stop();
    wait(&|| !business.service.is_busy());
    std::fs::rename(&share, root.0.join("away")).unwrap();
    assert_eq!(post(&hand, "comment", json!({"date": "2026/11/10", "line": "コイル", "group": "A", "text": "残る"})), 200);
    assert_eq!(hand.business.ask("before_exit", &json!({"wait": 1}), today()).unwrap(), 1);
    let conn = hand.business.local.connect().unwrap();
    assert_eq!(alltools_biz::calendar::store::get_meta(&conn, "unsent_at_exit").unwrap(), "1");
}
