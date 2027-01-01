//! 共有へ送る(ページ・集計・履歴・標準作業時間)と、共有から消すのが、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use alltools_biz::access_bridge::{Done, NotRun, Runner};
use alltools_biz::nippou::{push, store::raw};
use base64::Engine;
use chrono::NaiveDateTime;
use common::*;
use rusqlite::Connection;
use serde_json::{json, Value as J};

/// DB の表ぜんぶ(見本の `sql_rows` と同じ形)
fn dump(path: &Path) -> J {
    if !path.exists() {
        return json!({});
    }
    let conn = Connection::open(path).unwrap();
    let tables: Vec<(String, String)> = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    tables.into_iter().map(|(name, sql)| {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")).unwrap();
        let width = st.column_count();
        let rows: Vec<J> = st.query_map([], |r| (0..width).map(|i| Ok(enc(&raw(r.get_ref(i)?)))).collect::<rusqlite::Result<J>>()).unwrap().map(Result::unwrap).collect();
        (name, json!([sql.split_whitespace().collect::<Vec<_>>().join(" "), width, rows]))
    }).collect::<serde_json::Map<_, _>>().into()
}

/// 失敗を、Python の文(`[種類] 番号: 文`)へ
fn told(mut got: J, act: &str) -> J {
    if matches!(act, "pages" | "summaries") || got.get("kind").is_some() {
        let error = match (&got["held"], &got["kind"], &got["message"]) {
            (J::String(held), ..) => format!("[UNKNOWN] None: {held}"),
            (_, J::String(kind), m) => format!("[{kind}] {}: {}", got["number"].as_i64().map_or("None".into(), |n| n.to_string()), s(m)),
            (.., J::String(m)) => format!("[{}] None: {m}", if got["locked"] == true { "LOCK_CONFLICT" } else { "UNKNOWN" }),
            _ => String::new(),
        };
        let o = got.as_object_mut().unwrap();
        ["held", "kind", "number", "message", "raw", "locked"].iter().for_each(|k| drop(o.remove(*k)));
        o.insert("error".into(), json!(error));
    }
    got
}

struct Place<'a> {
    g: &'a J,
    temp: Temp,
    shared: String,
}

impl Place<'_> {
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.temp.0.join("置き場").join(name)
    }
    fn given(&self, a: &J) -> J {
        let mut given = plain(a);
        let shared = self.path(&self.shared);
        for (name, v) in [("places", json!([self.temp.0.join("手元.db")])), ("dest", json!({"places": [shared], "shown": shared})), ("standard", json!([self.path("標準作業時間.sqlite3")])), ("tables", self.g["tables"].clone()), ("turn", json!(pyunique())), ("terminal", json!("PC-1"))] {
            given[name] = v;
        }
        given
    }
    fn ask(&self, a: &J, runner: &Runner) -> J {
        push::answer_with(&self.given(a), now(self.g), runner).unwrap_or_else(|e| panic!("{a}: {e}"))
    }
}

fn pyunique() -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string()
}

fn now(g: &J) -> NaiveDateTime {
    s(&g["now"]).parse().unwrap()
}

/// 見本の場面を置く
fn stage<'a>(g: &'a J, scene: &J) -> Place<'a> {
    let place = Place { g, temp: Temp::new("push"), shared: s(&scene["shared"]).into() };
    drop(make_tables(&place.temp.0.join("手元.db"), &g["schema"], &scene["start"]));
    let kind = s(&scene["kind"]);
    if kind != "届かない" {
        std::fs::create_dir(place.temp.0.join("置き場")).unwrap();
    }
    let files = [place.path(&place.shared), place.path("標準作業時間.sqlite3")];
    for (path, tables) in files.iter().zip(list(&scene["before"])) {
        match kind {
            "壊れた" => std::fs::write(path, vec![b'x'; 5000]).unwrap(),
            "空" => std::fs::write(path, b"").unwrap(),
            _ if tables.as_object().unwrap().is_empty() => {}
            _ => build_db(path, tables),
        }
    }
    if let J::String(file) = &scene["file"] {
        let mut data = Vec::new();
        flate2::read::ZlibDecoder::new(&base64::engine::general_purpose::STANDARD.decode(file).unwrap()[..]).read_to_end(&mut data).unwrap();
        std::fs::write(&files[0], data).unwrap();
    }
    place
}

#[test]
fn 共有へ送る中身が全件同じ() {
    let g = golden("日6_送り.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let place = stage(&g, scene);
        let mut want = scene["before"].clone();
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let a = &step["given"];
            let scripts = Mutex::new(Vec::new());
            let says = a["says"].as_str().unwrap_or("").to_string();
            let execute = |script: &Path, _: Duration| -> Result<Done, NotRun> {
                scripts.lock().unwrap().push(std::fs::read_to_string(script).unwrap().replace("\r\n", "\n"));
                Ok(Done { stdout: says.clone(), ..Done::default() })
            };
            let mut got = told(place.ask(a, &Runner { execute: &execute, sleep: &|_| (), ..Runner::default() }), s(&a["act"]));
            if !a["says"].is_null() {
                got["scripts"] = json!(scripts.into_inner().unwrap());
                if a["act"] == "remove" {
                    // 断りの頭は、受けた Python が付ける
                    got["error"] = json!(match (&got["unread"], s(got["error"].as_str().map_or(&json!(""), |_| &got["error"]))) {
                        (J::String(why), _) => format!("共有の日報データ(Access)を開けません: {why}"),
                        (_, "") => String::new(),
                        (_, e) => format!("共有(Access)から消せませんでした: {}", e.split_once(": ").unwrap().1),
                    });
                    got.as_object_mut().unwrap().remove("unread");
                }
            }
            let at = || format!("場面{n}({}) {i} {a}", s(&scene["kind"]));
            d.same(at, &step["answer"], &enc_all(&placed(&got, &place.temp.0)));
            if let J::Array(after) = &step["after"] {
                let found = [dump(&place.path(&place.shared)), dump(&place.path("標準作業時間.sqlite3"))];
                for (k, name) in [" 共有", " 標準"].iter().enumerate() {
                    // 見本にあるのは、変わった表だけ
                    for (table, rows) in after[k].as_object().unwrap() {
                        want[k][table] = rows.clone();
                    }
                    d.same(|| at() + name, &want[k], &found[k]);
                }
            }
        }
    }
    d.end("日6 共有へ送る");
}

/// 中身のある場面を1つ(共有はまだ無い)
fn plain_stage(g: &J) -> (Place<'_>, Vec<J>) {
    let scene = list(&g["scenes"]).iter().find(|c| c["kind"] == "無い").unwrap();
    let head = &scene["start"]["daily_header"];
    let at = |name: &str| list(&head[0]).iter().position(|c| c == name).unwrap();
    let keys = list(&head[1]).iter().map(|r| json!([r[at("report_date")], r[at("line")], r[at("shift")], r[at("page")]])).collect();
    (stage(g, scene), keys)
}

fn count(path: &Path, table: &str) -> i64 {
    Connection::open(path).unwrap().query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| r.get(0)).unwrap()
}

#[test]
fn 同じ物を2回送っても増えない() {
    let g = golden("日6_送り.json");
    let (place, keys) = plain_stage(&g);
    let shifts: Vec<J> = keys.iter().map(|k| [s(&k[0]), s(&k[1]), s(&k[2])]).collect::<std::collections::BTreeSet<_>>().into_iter().map(|k| json!(k)).collect();
    let windows = vec![J::Null; shifts.len()];
    let asks = [json!({"act": "pages", "keys": keys}), json!({"act": "summaries", "keys": shifts}), json!({"act": "history"}), json!({"act": "standard", "keys": shifts, "roster": {}, "windows": windows})];
    let both = || [dump(&place.path(&place.shared)), dump(&place.path("標準作業時間.sqlite3"))];
    let send = || asks.iter().for_each(|a| {
        let got = place.ask(a, &Runner::default());
        assert!(got["ok"] != false && got["error"].as_str().unwrap_or("").is_empty(), "{got}");
    });
    send();
    let once = both();
    send();
    assert!(once == both(), "2回目で中身が変わった");
    assert!(once[0].as_object().unwrap().len() >= 9 && once[1].as_object().unwrap().len() == 2);
}

#[test]
fn 途中で切れたら何も残らず次で送れる() {
    let g = golden("日6_送り.json");
    let (place, keys) = plain_stage(&g);
    let (shared, ask) = (place.path(&place.shared), json!({"act": "pages", "keys": keys}));
    assert_eq!(place.ask(&json!({"act": "pages", "keys": [keys[0]]}), &Runner::default())["ok"], true);
    let before = dump(&shared);
    // 何枚目かで書けなくなる
    let conn = Connection::open(&shared).unwrap();
    let line = s(&keys[0][1]);
    conn.execute_batch(&format!("CREATE TRIGGER 切れる BEFORE INSERT ON \"T_日報ヘッダー_{line}\" WHEN (SELECT COUNT(*) FROM \"T_日報ヘッダー_{line}\") >= 2 BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END")).unwrap();
    let got = place.ask(&ask, &Runner::default());
    assert_eq!((&got["ok"], s(&got["message"])), (&json!(false), "disk I/O error"));
    conn.execute_batch("DROP TRIGGER 切れる").unwrap();
    assert!(before == only(dump(&shared), &before), "途中までの分が残った");
    // 書いている途中で PC が落ちた(取り消しの控えだけが残る)
    conn.execute_batch(&format!("PRAGMA cache_size=1; BEGIN IMMEDIATE; DELETE FROM \"T_日報ヘッダー_{line}\"; CREATE TABLE ごみ (a); INSERT INTO ごみ WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3000) SELECT hex(randomblob(50)) FROM n")).unwrap();
    let fallen = place.path("落ちた.sqlite3");
    std::fs::copy(&shared, &fallen).unwrap();
    std::fs::copy(shared.with_extension("sqlite3-journal"), fallen.with_extension("sqlite3-journal")).unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    drop(conn);
    let place = Place { shared: "落ちた.sqlite3".into(), ..place };
    assert_eq!(place.ask(&ask, &Runner::default())["ok"], true);
    assert!(dump(&fallen).get("ごみ").is_none());
    assert_eq!(count(&fallen, &format!("T_日報ヘッダー_{line}")), keys.iter().filter(|k| k[1] == line).count() as i64);
}

/// `like` にある表だけ
fn only(all: J, like: &J) -> J {
    like.as_object().unwrap().keys().map(|k| (k.clone(), all[k].clone())).collect::<serde_json::Map<_, _>>().into()
}

#[test]
fn 二台が同時に送っても混ざらない() {
    let g = golden("日6_送り.json");
    let (place, keys) = plain_stage(&g);
    let shared = place.path(&place.shared);
    std::thread::scope(|scope| {
        for turn in 0..4 {
            let (place, keys) = (&place, &keys);
            scope.spawn(move || {
                for i in 0..6 {
                    let part: Vec<&J> = keys.iter().skip((turn + i) % 3).collect();
                    let got = place.ask(&json!({"act": "pages", "keys": part}), &Runner::default());
                    assert_eq!(got["ok"], true, "{got}");
                }
            });
        }
    });
    let mut want = plain_stage(&g).0;
    want.shared = "一台.sqlite3".into();
    assert_eq!(want.ask(&json!({"act": "pages", "keys": keys}), &Runner::default())["ok"], true);
    let sorted = |path: &Path| {
        let mut all = dump(path);
        for t in all.as_object_mut().unwrap().values_mut() {
            t[2].as_array_mut().unwrap().sort_by_key(|r| r.to_string());
        }
        all
    };
    assert!(sorted(&shared) == sorted(&want.path("一台.sqlite3")), "1台で送ったときと中身が違う");
}

#[test]
fn ほかが書き終わらなければ何も書かずに断る() {
    let g = golden("日6_送り.json");
    let (place, keys) = plain_stage(&g);
    let shared = place.path(&place.shared);
    assert_eq!(place.ask(&json!({"act": "pages", "keys": [keys[0]]}), &Runner::default())["ok"], true);
    let conn = Connection::open(&shared).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let got = place.ask(&json!({"act": "pages", "keys": keys}), &Runner::default());
    assert_eq!((&got["ok"], &got["locked"]), (&json!(false), &json!(true)), "{got}");
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(place.ask(&json!({"act": "pages", "keys": keys}), &Runner::default())["ok"], true);
}
