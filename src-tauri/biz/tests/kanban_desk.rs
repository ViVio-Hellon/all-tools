//! 看板: 盤・手元DB・共有DB。何台かで1つの共有DB を使う場面を、Python と同じ順に流して比べる
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use alltools_biz::kanban::desk::Desk;
use alltools_biz::kanban::shared::SharedDb;
use alltools_biz::kanban::store::Source;
use alltools_biz::log;
use alltools_biz::pyjson::dumps;
use chrono::NaiveDateTime;
use common::*;
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};
use sha2::Digest;

const TABLES: [&str; 9] = ["meta", "line_source", "kanban_item", "line_status", "operation_log", "app_lock", "kanban_event", "kanban_comment", "comment_read"];

fn show(v: Sql) -> J {
    match v {
        Sql::Null => J::Null,
        Sql::Integer(i) => json!(i),
        Sql::Real(x) => json!(x),
        Sql::Text(t) => json!(t),
        Sql::Blob(b) => json!(hex(&b)),
    }
}

fn rows_of(c: &Connection, sql: &str) -> rusqlite::Result<(Vec<String>, Vec<Vec<Sql>>)> {
    let mut st = c.prepare(sql)?;
    let names: Vec<String> = st.column_names().into_iter().map(String::from).collect();
    let n = names.len();
    let rows = st.query_map([], |r| (0..n).map(|i| r.get(i)).collect())?.collect::<Result<_, _>>()?;
    Ok((names, rows))
}

/// 手元DB の表ぜんぶ(見本の `dump_db` と同じ形)
fn local(path: &Path) -> J {
    let c = Connection::open(path).unwrap();
    TABLES.iter().map(|t| {
        let (names, rows) = rows_of(&c, &format!("SELECT * FROM {t} ORDER BY rowid")).unwrap();
        let mut out = vec![json!(names)];
        out.extend(rows.into_iter().map(|r| r.into_iter().map(|v| if let Sql::Real(x) = v { f(x) } else { show(v) }).collect::<J>()));
        J::Array(out)
    }).collect()
}

/// 共有のファイル1つ(表の形と中身)
fn shared(path: &Path) -> J {
    if std::fs::metadata(path).map_or(true, |m| m.len() == 0) {
        return J::Null;
    }
    let c = Connection::open(path).unwrap();
    let (_, tables) = rows_of(&c, "SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
    tables.into_iter().map(|t| {
        let name = show(t[0].clone());
        let mut out = vec![name.clone(), show(t[1].clone())];
        out.extend(rows_of(&c, &format!("SELECT rowid, * FROM [{}] ORDER BY rowid", s(&name))).unwrap().1.into_iter().map(|r| r.into_iter().map(show).collect::<J>()));
        J::Array(out)
    }).collect()
}

/// 手元DB の中身だけを、前の時点へ戻す(送った直後に落ちた形)
fn undo(path: &Path, kept: Vec<(Vec<String>, Vec<Vec<Sql>>)>) {
    let mut c = Connection::open(path).unwrap();
    let t = c.transaction().unwrap();
    for (table, (_, rows)) in TABLES.iter().zip(kept) {
        t.execute(&format!("DELETE FROM {table}"), []).unwrap();
        let names = rows_of(&t, &format!("SELECT * FROM {table} LIMIT 0")).unwrap().0;
        for r in rows {
            t.execute(&format!("INSERT INTO {table} (rowid, {}) VALUES ({})", names.join(", "), vec!["?"; names.len() + 1].join(", ")), params_from_iter(r)).unwrap();
        }
    }
    t.commit().unwrap();
}

struct Room {
    root: PathBuf,
    clock: Arc<Mutex<NaiveDateTime>>,
    source: Source,
    pcs: BTreeMap<String, Arc<Desk>>,
}
impl Room {
    fn new(root: &Path) -> Self {
        let clock = Arc::new(Mutex::new(NaiveDateTime::default()));
        let (now, count) = (clock.clone(), AtomicU32::new(0));
        let source = Source { now: Arc::new(move || *now.lock().unwrap()), uid: Arc::new(move || format!("u{:05}", count.fetch_add(1, Ordering::SeqCst) + 1)) };
        Self { root: root.into(), clock, source, pcs: BTreeMap::new() }
    }
    fn place(&self, v: &J) -> J {
        serde_json::from_str(&dumps(v).replace("<場所>", dumps(&json!(self.root.display().to_string())).trim_matches('"'))).unwrap()
    }
    fn steady(&self, v: &J) -> String {
        dumps(v).replace(dumps(&json!(self.root.display().to_string())).trim_matches('"'), "<場所>").replace("<場所>\\\\", "<場所>/")
    }
    /// 500 字で切る文に道が入るので、切れる所が場所の長さで変わる。はじめの方だけを比べる
    fn short(&self, v: &mut J) {
        if v.is_string() {
            *v = json!(s(&serde_json::from_str(&self.steady(v)).unwrap()).chars().take(90).collect::<String>());
        }
    }
    fn db(&self, who: &str) -> PathBuf {
        self.root.join(who).join("kanban.sqlite3")
    }

    fn work(&mut self, who: &str, ask: &J) -> Result<J, String> {
        let given = self.place(&ask[1]);
        match s(&ask[0]) {
            "open" => {
                std::fs::create_dir_all(self.root.join(who)).unwrap();
                let mut given = given;
                given["cache"] = json!(self.root.join("cache").display().to_string());
                self.pcs.insert(who.into(), Desk::open(&given, self.source.clone())?);
                Ok(J::Null)
            }
            "sql" => {
                make_db(&self.root.join(s(&ask[1])), &list(ask)[2..].iter().cloned().collect());
                for name in ["看板マスタ.sqlite3", "看板マスタ2.sqlite3"] {
                    SharedDb { path: self.root.join(name).display().to_string(), cache: self.root.join("cache"), busy: Default::default(), max_retry: 0, copies: Default::default() }.forget();
                }
                Ok(J::Null)
            }
            "hide" => {
                let (a, b) = (self.root.join("看板マスタ.sqlite3"), self.root.join("よけた"));
                if ask[1] == true { std::fs::rename(a, b).unwrap() } else { std::fs::rename(b, a).unwrap() }
                Ok(J::Null)
            }
            "twice" => {
                let desk = self.pcs[who].clone();
                let c = Connection::open(self.db(who)).unwrap();
                let kept = TABLES.iter().map(|t| rows_of(&c, &format!("SELECT rowid, * FROM {t} ORDER BY rowid")).unwrap()).collect();
                drop(c);
                desk.ask("send", &given)?;
                undo(&self.db(who), kept);
                desk.ask("send", &given)
            }
            "close" => {
                self.pcs.remove(who).unwrap().close();
                Ok(J::Null)
            }
            what => self.pcs[who].ask(what, &given),
        }
    }
}

fn hush(v: &mut J) {
    if let Some(o) = v.as_object_mut() {
        o.remove("closed_day");
        o.remove("ref");
        if let Some(d) = o.get_mut("draft_scope") {
            *d = json!(d.as_str().is_some_and(|t| !t.is_empty()));
        }
        if let Some(e) = o.get_mut("error") {
            hush(e);
        }
    }
}

#[test]
fn 何台かで使う場面が全件同じ() {
    let g = golden("看3_盤.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let tmp = Temp::new("kanban_desk");
        let root = tmp.0.canonicalize().map(|p| PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))).unwrap();
        for (name, made) in ["看板マスタ.sqlite3", "看板マスタ2.sqlite3"].iter().zip(list(&scene["shared"])) {
            make_db(&root.join(name), made);
        }
        if scene["past"] == true {
            std::fs::write(root.join("看板履歴.sqlite3"), "").unwrap();
        }
        let mut room = Room::new(&root);
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let (who, asks) = (s(&step[0]), list(&step[2]));
            *room.clock.lock().unwrap() = s(&step[1]).parse().unwrap();
            let heard: Arc<Mutex<Vec<J>>> = Arc::default();
            let keep = heard.clone();
            let mut got = Ok(J::Null);
            log::with(Arc::new(move |name: &str, level: log::Level, t: &str| {
                if level.name() != "DEBUG" && !t.starts_with("起動時の取り込み: ") {
                    keep.lock().unwrap().push(json!([name, level.name(), t.split('\n').next().unwrap()]));
                }
            }), || for (k, ask) in asks.iter().enumerate() {
                let done = room.work(who, ask);
                if k == 0 || done.is_err() {
                    got = done;
                }
            });
            let what = s(&asks[0][0]);
            let mut got = got.unwrap_or_else(|e| json!({"err": e}));
            let want = &step[3];
            if want["err"].is_string() {
                got = if got["err"].is_string() || got["status"] == 500 { want.clone() } else { got };
            } else {
                match what {
                    "board" => {
                        hush(&mut got["body"]);
                        if let Some(v) = got["body"].get_mut("import_problem") {
                            room.short(v);
                        }
                    }
                    "import" | "reconnect" => got = got["summary"].clone(),
                    "store" => {}
                    _ if got["err"].is_null() => got = J::Null,
                    _ => {}
                }
            }
            let name = || format!("場面{n} {i} {who} {}", asks[0]);
            let logs = J::Array(heard.lock().unwrap().clone());
            d.same(|| format!("{} の答え", name()), want, &serde_json::from_str(&room.steady(&got)).unwrap());
            d.same(|| format!("{} の記録", name()), &step[4], &serde_json::from_str(&room.steady(&logs)).unwrap());
            let dbs = |d: &mut Diff, what: &str, want: &J, got: J| {
                let text = room.steady(&got);
                let sha = hex(&sha2::Sha256::digest(&text))[..16].to_string();
                d.same(|| format!("{} の{what}", name()), want, &json!(if want.as_str().is_some_and(|w| w.len() == 16) { sha } else { text }));
            };
            let mut mine = if room.pcs.contains_key(who) || what == "close" { local(&room.db(who)) } else { J::Null };
            for row in mine.get_mut(0).and_then(J::as_array_mut).into_iter().flatten().filter(|r| r[0] == "last_import_problem") {
                room.short(&mut row[1]);
            }
            dbs(&mut d, "手元DB", &step[5], mine);
            dbs(&mut d, "共有DB", &step[6], ["看板マスタ.sqlite3", "看板マスタ2.sqlite3", "看板履歴.sqlite3"].iter().map(|n| shared(&root.join(n))).collect());
            if d.bad.len() > 3 {
                break;
            }
        }
    }
    d.end("看3 盤と共有DB");
}

#[test]
fn 手元DBの形は_Python_と同じ() {
    let read = |p: &str| std::fs::read_to_string(repo().join(p)).unwrap().replace("\r\n", "\n");
    assert_eq!(read("tools/kanban/kanban/db/schema.sql"), read("src-tauri/biz/src/kanban/store.sql"));
}

/// 現場と倉庫の2台が、裏の仕事も動かしたまま、同じ共有DB へ同時に書く
#[test]
fn 二台が同時に書いても失わない() {
    let tmp = Temp::new("kanban_two");
    let master = tmp.0.join("看板マスタ.sqlite3");
    {
        let c = Connection::open(&master).unwrap();
        c.execute_batch("CREATE TABLE [看板_LVC] ([管理番号] TEXT, [資材] TEXT, [サイズ] TEXT, [欲] TEXT, [不] TEXT, [更新日] TEXT, [発送] TEXT, [倉庫確認日時] TEXT, [常設品] TEXT, [保留] TEXT, [注文中日時] TEXT); CREATE TABLE [Form状態管理] ([ライン名] TEXT, [状態] TEXT, [更新日時] TEXT, [ホスト名] TEXT);").unwrap();
        for n in 1..=24 {
            c.execute("INSERT INTO [看板_LVC] VALUES (?, '紙', '大', '', '〇', '', '', '', '', '', '')", [n.to_string()]).unwrap();
        }
    }
    let open = |name: &str, mode: &str, line: &str| {
        std::fs::create_dir_all(tmp.0.join(name)).unwrap();
        let place = |n: &str| tmp.0.join(n).display().to_string();
        let given = json!({"path": place(&format!("{name}/kanban.sqlite3")), "host": name, "pc": name, "mode": mode, "line": line, "view_site": false, "shared": place("看板マスタ.sqlite3"),
                           "history": place("看板履歴.sqlite3"), "cache": place(&format!("{name}/cache")), "busy_ms": 8000, "max_retry": 3, "import_every": 1, "export_every": 1});
        let desk = Desk::open(&given, Source::default()).unwrap();
        desk.ask("begin", &json!({"import_now": true})).unwrap();
        desk.ask("presence", &json!({"name": if line.is_empty() { "倉庫" } else { line }})).unwrap();
        desk
    };
    let (site, store) = (open("PC-1", "site", "LVC"), open("PC-2", "warehouse", ""));
    let rows = |desk: &Desk| desk.store.items("LVC").unwrap();
    let press = |desk: &Arc<Desk>, route: &str, no: &str, rev: i64| desk.ask("board", &json!({"route": route, "args": {}, "body": {"line": "LVC", "mgmt_no": no, "rev": rev}})).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| for n in 1..=24 {
            let it = rows(&site).into_iter().find(|i| i.mgmt_no == n.to_string()).unwrap();
            assert_eq!(press(&site, "order", &it.mgmt_no, it.rev)["status"], 200);
            press(&site, "order", &it.mgmt_no, it.rev); // 同じ物を2回送る → 2回目は「競合」
            std::thread::sleep(std::time::Duration::from_millis(40));
        });
        s.spawn(|| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(50);
            while rows(&store).iter().any(|i| !i.is_shipped()) {
                assert!(std::time::Instant::now() < end, "発送し終わらない");
                store.ask("import", &J::Null).unwrap();
                for it in rows(&store).into_iter().filter(|i| i.needs_shipping()) {
                    press(&store, "ship", &it.mgmt_no, it.rev);
                }
            }
        });
    });
    site.close();
    store.close();
    for desk in [&site, &store] {
        let left = desk.store.unsent().unwrap();
        assert!(!left.to_shared() && !left.to_history(), "{left:?}");
        assert!(desk.store.sync_failures().unwrap().is_empty() && desk.store.dropped_notices().unwrap().is_empty());
    }
    let one = |path: &Path, sql: &str| -> i64 { Connection::open(path).unwrap().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(one(&master, "SELECT COUNT(*) FROM [看板_LVC] WHERE [欲]='〇' AND [発送]='〇' AND [更新日]<>''"), 24);
    assert_eq!(one(&master, "SELECT COUNT(*) FROM [Form状態管理] WHERE [状態]='閉'"), 2);
    let history = tmp.0.join("看板履歴.sqlite3");
    for kind in ["出した", "発送"] {
        assert_eq!(one(&history, &format!("SELECT COUNT(DISTINCT [管理番号]) FROM [看板履歴] WHERE [出来事]='{kind}'")), 24, "{kind}");
        assert_eq!(one(&history, &format!("SELECT COUNT(*) FROM [看板履歴] WHERE [出来事]='{kind}'")), 24, "{kind}");
    }
    assert_eq!(one(&history, "SELECT COUNT(*) - COUNT(DISTINCT [ID]) FROM [看板履歴]"), 0);
}
