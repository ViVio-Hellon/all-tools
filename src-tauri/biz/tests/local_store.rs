//! 土3 手元DB: Python の答えと全件同じか・壊れたとき・同時に作るとき
#![allow(non_snake_case)]
mod common;

use std::time::Duration;

use alltools_biz::connection::{self as con, OpenError};
use alltools_biz::sqlite_toolkit::{self as kit, Retry, Target};
use alltools_biz::pyjson;
use common::*;
use rusqlite::Connection;
use serde_json::{json, Value as J};

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn 手元DBの読み書きが全件同じ() {
    let g = golden("土3_手元.json");
    let no = Retry { max: 0, wait_sec: 0.0 };
    let mut d = Diff::default();
    for run in list(&g["runs"]) {
        let conn = Connection::open_in_memory().unwrap();
        for sql in list(&g["first"]) {
            conn.execute(s(sql), []).unwrap();
        }
        for (a, want) in list(&run[0]).iter().zip(list(&run[1])) {
            let values = |v: &J| list(v).iter().map(value).collect::<Vec<_>>();
            let up = |r: kit::UpdateResult| json!([r.ok, r.rowcount, r.reason, r.error]);
            let ex = |r: kit::ExecResult| json!([r.ok, r.rowcount, r.error]);
            let got = match s(&a[0]) {
                "insert" => ex(kit::insert_record(&conn, "t", &pairs(&a[1]), no)),
                "key" => up(kit::update_record(&conn, "t", Target::Key(s(&a[1]), value(&a[2])), &pairs(&a[3]), no)),
                "where" => up(kit::update_record(&conn, "t", Target::Where(s(&a[1]), values(&a[2])), &pairs(&a[3]), no)),
                "exec" => ex(kit::execute_with_retry(&conn, s(&a[1]), &values(&a[2]), "SQL", no)),
                "all" => json!(kit::fetch_all(&conn, s(&a[1]), &values(&a[2]), "SELECT", no).map(|r| rows(&r))),
                _ => json!(kit::fetch_one(&conn, s(&a[1]), &values(&a[2]), "SELECT", no).map(|r| rows(&[r])[0].clone())),
            };
            d.same(|| format!("{a}"), want, &got);
        }
    }
    for m in list(&g["locks"]) {
        d.same(|| format!("言い方 {m}"), &m[1], &json!(kit::is_lock_error(s(&m[0]))));
    }
    for m in list(&g["sanitize"]) {
        d.same(|| format!("空白 {m}"), &m[1], &json!(kit::sanitize_for_db(s(&m[0]))));
    }
    for r in list(&g["json"]) {
        let v = &r[0];
        d.same(|| format!("JSON {v}"), &json!([r[1], r[2], r[3], r[4], r[5]]),
               &json!([pyjson::dumps(v), pyjson::dumps_sorted(v), pyjson::dumps_indent(v, 2), pyjson::dumps_indent(v, 1), pyjson::py_str(v)]));
    }
    d.end("土3 手元DB の読み書き");
}

#[test]
fn 読めないと無いを混ぜない() {
    let g = golden("土3_手元.json");
    let mut d = Diff::default();
    for o in list(&g["opens"]) {
        let root = Temp::new("biz_open");
        for name in list(&o[0]) {
            std::fs::write(root.0.join(s(name)), "").unwrap();
        }
        let path = root.0.join(s(&o[1]));
        let state = con::file_state(&path).map_or(json!({"err": true}), |b| json!(b));
        let base = o[3].as_str().map(|b| if b == "." { root.0.clone() } else { root.0.join(b) });
        let got = con::open_rw(&path, o[2].as_bool().unwrap(), base.as_deref(), TIMEOUT)
            .and_then(|c| Ok(c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))?));
        let mut left = Vec::new();
        let mut dirs = vec![root.0.clone()];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.path().is_dir() { dirs.push(e.path()) } else { left.push(e.path().strip_prefix(&root.0).unwrap().to_string_lossy().replace('\\', "/")) }
            }
        }
        left.sort();
        d.same(|| format!("開く {o}"), &json!([o[4], o[5], o[6]]), &json!([state, no_place(&said(got, |n| json!(n)), &root.0), left]));
    }
    let root = Temp::new("biz_junk");
    let junk = root.0.join("a.db");
    std::fs::write(&junk, vec![b'x'; 5000]).unwrap();
    let judge = |r: rusqlite::Result<usize>| json!(con::is_broken_db_error(&r.unwrap_err()));
    let memory = Connection::open_in_memory().unwrap();
    memory.execute_batch("CREATE TABLE t (a UNIQUE); INSERT INTO t VALUES (1)").unwrap();
    let got = json!({
        "壊れた中身": judge(Connection::open(&junk).unwrap().query_row("SELECT * FROM t", [], |_| Ok(0))),
        "無い表": judge(memory.execute("DELETE FROM 無い", [])),
        "重なり": judge(memory.execute("INSERT INTO t VALUES (1)", [])),
        "開けない": judge(Connection::open(root.0.join("無い").join("a.db")).map(|_| 0)),
    });
    d.same(|| "壊れているか".into(), &g["judged"], &got);
    d.end("土3 開き方");
}

#[test]
fn 壊れたDBは消さずに脇へよける() {
    let root = Temp::new("biz_broken");
    let path = root.0.join("手元.db");
    std::fs::write(&path, vec![b'x'; 5000]).unwrap();
    std::fs::write(root.0.join("手元.db-wal"), "wal").unwrap();
    let make = |c: &Connection| c.execute_batch("CREATE TABLE IF NOT EXISTS t (a)");
    let why = con::connect(&path, make).unwrap_err();
    assert!(matches!(&why, OpenError::Sqlite(e) if con::is_broken_db_error(e)), "{why}");
    let moved = con::set_aside_broken(&path).unwrap();
    assert!(moved.file_name().unwrap().to_string_lossy().starts_with("手元.db.broken-"));
    assert_eq!(std::fs::read(&moved).unwrap(), vec![b'x'; 5000]);
    let c = con::connect(&path, make).unwrap();
    let (mode, keys): (String, i64) = (c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap(), c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap());
    assert_eq!((mode.as_str(), keys), ("wal", 1));
    let r = con::connect_readonly(&path, TIMEOUT).unwrap();
    assert!(r.execute("INSERT INTO t VALUES (1)", []).is_err(), "読むだけの接続では書けない");
}

#[test]
fn 同時に作っても片方が消えない() {
    for _ in 0..20 {
        let root = Temp::new("biz_race");
        let path = root.0.join("共有.db");
        std::thread::scope(|scope| {
            for i in 0..4 {
                let path = &path;
                scope.spawn(move || {
                    // 作られた瞬間に当たると「少しして自動でやり直します」と断る(Python も同じ)。画面と同じように、やり直す
                    let c = (0..50).find_map(|_| match con::open_rw(path, true, None, TIMEOUT) {
                        Err(OpenError::Unreadable(_)) => {
                            std::thread::sleep(Duration::from_millis(10));
                            None
                        }
                        other => Some(other.unwrap()),
                    }).unwrap();
                    c.execute_batch(&format!("CREATE TABLE t{i} (a)")).unwrap();
                });
            }
        });
        let c = Connection::open(&path).unwrap();
        assert_eq!(c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 1);
    }
}

#[test]
fn 他が使っているときだけ待ってやり直す() {
    let root = Temp::new("biz_lock");
    let path = root.0.join("a.db");
    let (a, b) = (Connection::open(&path).unwrap(), Connection::open(&path).unwrap());
    b.busy_timeout(Duration::ZERO).unwrap();
    a.execute_batch("CREATE TABLE t (x); BEGIN IMMEDIATE; INSERT INTO t VALUES (1)").unwrap();
    let begin = std::time::Instant::now();
    let r = kit::execute_with_retry(&b, "INSERT INTO t VALUES (2)", &[], "試験", Retry { max: 1, wait_sec: 0.4 });
    assert_eq!((r.ok, r.error.as_deref()), (false, Some("database is locked")));
    let took = begin.elapsed().as_secs_f64();
    assert!((0.4..1.2).contains(&took), "やり直しは決めた回数だけ(1回なら 0.4 秒待って1度): {took}");
    let free = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        a.execute_batch("COMMIT").unwrap();
    });
    let r = kit::execute_with_retry(&b, "INSERT INTO t VALUES (2)", &[], "試験", Retry { max: 5, wait_sec: 0.1 });
    free.join().unwrap();
    assert!(r.ok && r.rowcount == 1, "{r:?}");
}

/// 「無い」と見た直後に別の端末が作っても、「読めない」と断らない(2台が同時に初めて保存したとき)
#[test]
fn just_made_by_another() {
    let root = std::env::temp_dir().join(format!("alltools-made-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for i in 0..3000 {
        let path = root.join(format!("{i}.sqlite3"));
        std::thread::scope(|s| {
            s.spawn(|| std::fs::write(&path, "x").unwrap());
            assert!(con::file_state(&path).is_ok(), "{i}回目に断った");
        });
    }
    std::fs::remove_dir_all(&root).unwrap();
}
