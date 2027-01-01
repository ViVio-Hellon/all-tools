//! 土2 共有の読み方(日報・カレンダー): Python の答えと全件同じか・壊れたとき・使用中の決まり
#![allow(non_snake_case)]
mod common;

use std::path::Path;
use std::time::Duration;

use alltools_biz::calendar_source_db::{self as cs, SourceError};
use alltools_biz::pynum::Value;
use alltools_biz::source_db::{self as ns, Copier};
use common::*;
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn values(v: &J) -> Vec<Value> {
    list(v).iter().map(value).collect()
}
fn names(v: &[std::path::PathBuf]) -> J {
    v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
}
fn copier(root: &Path) -> Copier {
    let mut c = Copier::new(&root.join("写し"));
    c.wait = Duration::ZERO;
    c
}

/// 日報とカレンダーの接続を、同じ書き方で動かす
trait Kit {
    fn run(&self, op: &J) -> J;
}
macro_rules! kit {
    ($t:ty) => {
        impl Kit for $t {
            fn run(&self, op: &J) -> J {
                let a = |i: usize| pairs(&op[i]);
                match s(&op[0]) {
                    "insert" => said(self.insert(s(&op[1]), &a(2)), |n| json!(n)),
                    "update" => said(self.update(s(&op[1]), &a(2), &a(3)), |n| json!(n)),
                    "delete" => said(self.delete(s(&op[1]), &a(2)), |n| json!(n)),
                    "execute" => said(self.execute(s(&op[1]), &values(&op[2])), |n| json!(n)),
                    _ => said(self.query(s(&op[1]), &values(&op[2])), |r| rows(&r)),
                }
            }
        }
    };
}
kit!(ns::SourceConnection);
kit!(cs::SourceConnection);

const ALL: &str = "SELECT * FROM \"表\" ORDER BY \"番号\"";

#[test]
fn 読んだ中身が全件同じ() {
    let g = golden("土2_共有.json");
    let mut d = Diff::default();
    for p in list(&g["copy_names"]) {
        d.same(|| format!("写しの名前 {}", p[0]), &p[1], &json!(ns::copy_name(Path::new(s(&p[0])))));
    }
    for r in list(&g["reads"]) {
        let (root, want) = (Temp::new("biz_read"), &r[2]);
        let db = root.0.join(s(&r[0]));
        make_db(&db, &r[1]);
        let c = copier(&root.0);
        let tables = c.list_tables(&db).unwrap();
        let mut same = |key: &str, got: J| d.same(|| format!("{} {key}", r[1]), &want[key], &got);
        same("counts", json!(c.table_counts(&db).unwrap()));
        same("each", tables.iter().map(|t| json!([t, c.columns(&db, t).unwrap(), rows(&c.read_table(&db, t).unwrap())])).collect());
        same("missing", json!([c.columns(&db, "無い表").unwrap(), said(c.read_table(&db, "無い表"), |_| J::Null)]));
        same("tables", json!(tables));
        same("query", json!([said(c.read_query(&db, "SELECT ? AS a, ? AS b, 1 AS a", &["あ".into(), Value::Null]), |r| rows(&r)),
                             said(c.read_query(&db, "壊れた文", &[]), |_| J::Null)]));
        let p = c.probe(&db);
        same("probe", json!([p.exists, p.is_sqlite, p.sidecars, p.journal, p.tables, p.error, p.ok()]));

        let conn = cs::connect(&db, true).unwrap();
        let listed = conn.table_names().unwrap();
        let each: J = listed.iter().filter(|t| !t.contains('"')).map(|t| {
            let all = conn.query(&format!("SELECT * FROM {}", cs::quote_identifier(t).unwrap()), &[]).unwrap();
            json!([t, conn.columns(t).unwrap(), rows(&all), conn.has_table(t).unwrap(), conn.has_index(t).unwrap()])
        }).collect();
        same("calendar", json!([conn.way, listed, each, conn.has_table("無い表").unwrap()]));
        same("calendar_missing", said(conn.query("SELECT * FROM 無い表", &[]), |_| J::Null));
        let p = cs::probe(Some(&db));
        same("calendar_probe", json!([p.ok, p.is_sqlite, p.sidecars, p.journal, p.opened_by, p.tables, p.error, p.hint()]));
    }
    d.end("土2 読んだ中身");
}

#[test]
fn 開けないときの断り方が同じ() {
    let g = golden("土2_共有.json");
    let mut d = Diff::default();
    for b in list(&g["bad"]) {
        let root = Temp::new("biz_bad");
        let path = root.0.join(s(&b[0]));
        if !b[1].is_null() {
            std::fs::write(&path, unhex(s(&b[1]["b"]))).unwrap();
        }
        let c = copier(&root.0);
        let p = c.probe(&path);
        let counts = c.table_counts(&path).map_or(json!({}), |v| json!(v));
        let got = json!([said(c.read_table(&path, "表"), |_| J::Null), counts, c.list_tables(&path).unwrap_or_default(),
                         [json!(p.exists), json!(p.is_sqlite), json!(p.sidecars), json!(p.journal), json!(p.tables), json!(p.error), json!(p.ok())]]);
        d.same(|| format!("日報 {}", b[0]), &b[2], &no_place(&got, &root.0));
        let p = cs::probe(Some(&path));
        let why = if b[1].is_null() { said(cs::connect(&path, true), |_| J::Null) } else { J::Null };
        d.same(|| format!("カレンダー {}", b[0]), &b[3], &no_place(&json!([why, p.ok, p.is_sqlite, p.opened_by, p.hint()]), &root.0));
    }
    let e = std::io::Error::other("つながらない");
    d.same(|| "読めない文".into(), &g["unreadable"], &json!(cs::unreadable_message(Path::new("X:/共有"), &e.to_string())));
    d.end("土2 開けないとき");
}

#[test]
fn 書いた結果が全件同じ() {
    let g = golden("土2_共有.json");
    let mut d = Diff::default();
    let new = || {
        let root = Temp::new("biz_write");
        let db = root.0.join("元.sqlite3");
        make_db(&db, &g["table"]);
        (root, db)
    };
    for w in list(&g["writes"]) {
        let (_a, one) = new();
        let (_b, two) = new();
        let kits: [Box<dyn Kit>; 2] = [Box::new(ns::SourceConnection::open(&one, false).unwrap()), Box::new(cs::connect(&two, false).unwrap())];
        for (i, k) in kits.iter().enumerate() {
            let mut got: Vec<J> = list(&w[0]).iter().map(|op| k.run(op)).collect();
            got.push(k.run(&json!(["query", ALL, []])));
            d.same(|| format!("{} {}", ["日報", "カレンダー"][i], w[0]), &w[i + 1], &json!(got));
        }
    }
    for t in list(&g["groups"]) {
        let (_a, one) = new();
        let c = ns::SourceConnection::open(&one, false).unwrap();
        let done = c.transaction(|c| list(&t[0]).iter().try_for_each(|op| {
            if s(&op[0]) == "insert" { c.insert(s(&op[1]), &pairs(&op[2])) } else { c.delete(s(&op[1]), &pairs(&op[2])) }.map(|_| ())
        }));
        d.same(|| format!("まとめ書き {}", t[0]), &json!([t[1], t[2]]), &json!([said(done, |()| J::Null), rows(&c.query(ALL, &[]).unwrap())]));
    }
    let (_a, db) = new();
    let c = cs::connect(&db, false).unwrap();
    for u in list(&g["unless"][0]) {
        let got = c.insert_unless("表", &pairs(&u[0]), "SELECT COUNT(*) FROM \"表\" WHERE \"名\" = ?", &[value(&u[1])]);
        d.same(|| format!("無ければ入れる {u}"), &u[2], &said(got, |b| json!(b)));
    }
    d.same(|| "無ければ入れる(中身)".into(), &g["unless"][1], &rows(&c.query(ALL, &[]).unwrap()));
    let c = cs::connect(&db, true).unwrap();
    let x = [("名", Value::from("x"))];
    d.same(|| "読むだけの接続".into(), &g["unless"][2],
           &json!([said(c.insert("表", &x), |n| json!(n)), said(c.insert_unless("表", &x, "SELECT 0", &[]), |b| json!(b))]));
    d.end("土2 書いた結果");
}

#[test]
fn 文の組み立てと探し方が全件同じ() {
    let g = golden("土2_共有.json");
    let mut d = Diff::default();
    let built = |r: cs::Source<cs::Built>| said(r, |(sql, v)| json!([sql, v.iter().map(enc).collect::<Vec<_>>()]));
    for b in list(&g["builds"]) {
        let (t, v) = (s(&b[0]), pairs(&b[1]));
        let got = json!([built(cs::build_insert(t, &v)), built(cs::build_delete(t, &v)), built(cs::build_delete_one(t, &v)),
                         built(cs::build_update(t, &[("v", Value::Float(2.5))], &v)), built(cs::build_update(t, &v, &[("k", Value::Int(1))]))]);
        d.same(|| format!("組み立て {} {}", b[0], b[1]), &json!([b[2], b[3], b[4], b[5], b[6]]), &got);
    }
    for q in list(&g["quotes"]) {
        d.same(|| format!("名前 {}", q[0]), &json!([q[1], q[2]]),
               &json!([ns::quote_identifier(s(&q[0])), said(cs::quote_identifier(s(&q[0])), |t| json!(t))]));
    }
    for m in list(&g["messages"]) {
        let t = s(&m[0]);
        d.same(|| format!("断り方 {t}"), m, &json!([t, cs::is_lock_error(t), cs::is_duplicate_error(t), cs::is_missing_column_error(t),
                                                 cs::is_missing_table_error(t), cs::is_transient_error(t)]));
    }
    for x in list(&g["finds"]) {
        let root = Temp::new("biz_find");
        for file in list(&x[0]) {
            let path = root.0.join(s(file));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let asks: Vec<&str> = list(&x[1]).iter().map(s).collect();
        let show = |p: Option<std::path::PathBuf>| p.map_or(J::Null, |p| json!(p.display().to_string()));
        let checked = ["品名.db", "無い/無い.db"].map(|f| show(cs::file_checked(&root.0.join(f)).unwrap()));
        let got = json!([show(ns::find(&root.0, &asks)), asks.iter().map(|a| show(cs::find(&root.0, a, false).unwrap())).collect::<Vec<_>>(),
                         names(&cs::list_source_files(&root.0)),
                         checked,
                         cs::confirmed_absent(&root.0.join("無い").join("a")), names(&cs::list_source_files_checked(&root.0.join("無い")).unwrap())]);
        let mut want = x[2].clone();
        if cfg!(windows) {
            // Windows は大文字小文字を区別しない(`作業者.db` で `作業者.DB` も開ける)ので、探した結果だけを比べる
            for i in [0, 1, 3] {
                want[i] = J::Null;
            }
            let mut got = no_place(&got, &root.0);
            for i in [0, 1, 3] {
                got[i] = J::Null;
            }
            d.same(|| format!("探す {}", x[0]), &want, &got);
        } else {
            d.same(|| format!("探す {}", x[0]), &want, &no_place(&got, &root.0));
        }
    }
    d.end("土2 組み立てと探し方");
}

#[test]
fn 写しは元が変わったときだけ取り直す() {
    let root = Temp::new("biz_copy");
    let db = root.0.join("元.sqlite3");
    make_db(&db, &json!([["CREATE TABLE t (a)"], ["INSERT INTO t VALUES (1)"]]));
    let c = copier(&root.0);
    let copy = c.local_copy(&db).unwrap();
    let count = || c.table_counts(&db).unwrap()[0].1;
    assert_eq!(count(), 1);
    // 元が同じ間は、写しをそのまま使う(写しに印を付けて確かめる)
    Connection::open(&copy).unwrap().execute("INSERT INTO t VALUES (9)", []).unwrap();
    assert_eq!(count(), 2);
    std::thread::sleep(Duration::from_millis(20));
    let w = ns::SourceConnection::open(&db, false).unwrap();
    for n in 0..500 {
        w.insert("t", &[("a", Value::Int(n))]).unwrap();
    }
    drop(w);
    c.forget(Some(&db));
    assert_eq!(count(), 501);
    assert_eq!(std::fs::read_dir(root.0.join("写し")).unwrap().count(), 1, "途中のファイルが残らない");
}

#[test]
fn 途中で切れた写しは使わない() {
    let root = Temp::new("biz_torn");
    let db = root.0.join("元.sqlite3");
    make_db(&db, &json!([["CREATE TABLE t (a)"], ["INSERT INTO t VALUES (zeroblob(20000))"]]));
    let whole = std::fs::read(&db).unwrap();
    let c = copier(&root.0);
    let copy = c.local_copy(&db).unwrap();
    std::fs::write(&db, &whole[..whole.len() / 2]).unwrap();
    let why = c.local_copy(&db).unwrap_err();
    assert!(why.contains("を読める形で写せませんでした"), "{why}");
    assert_eq!(std::fs::read(&copy).unwrap(), whole, "前の写しは残る");
}

#[test]
fn カレンダーは使用中なら待ち_WALなら別の開き方をする() {
    let root = Temp::new("biz_cal");
    let db = root.0.join("元.sqlite3");
    make_db(&db, &json!([["CREATE TABLE t (a)"]]));
    let c = Connection::open(&db).unwrap();
    c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).unwrap();
    c.execute("INSERT INTO t VALUES (1)", []).unwrap();
    let r = cs::connect(&db, true).unwrap();
    assert_eq!((r.way, r.query("SELECT * FROM t", &[]).unwrap().len()), (cs::WAY_PLAIN, 1));
    assert!(matches!(r.insert("t", &[("a", Value::Int(1))]), Err(SourceError::Failed(_))));
    drop((r, c));

    let mut backups = cs::Backups::default();
    let place = root.0.join("控え");
    let one = backups.backup(&db, &place, 2, Duration::from_secs(300)).unwrap();
    assert_eq!(backups.backup(&db, &place, 2, Duration::from_secs(300)).unwrap(), one, "続けて書く間は1つ");
    for _ in 0..3 {
        backups.backup(&db, &place, 2, Duration::ZERO).unwrap();
    }
    assert_eq!(std::fs::read_dir(&place).unwrap().count(), 2, "古い控えは消える");
}

/// 書いている途中だけあるファイル(`-journal`)は、写している間に消える。消えたのは「書き終わった」なので、写しをあきらめない
#[test]
fn 写している間に書き終わっても_写せる() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let temp = Temp::new("vanish");
    let (path, journal) = (temp.0.join("元.sqlite3"), temp.0.join("元.sqlite3-journal"));
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1)").unwrap();
    let (copier, end) = (alltools_biz::source_db::Copier::new(&temp.0.join("写し")), AtomicBool::new(false));
    std::thread::scope(|all| {
        all.spawn(|| while !end.load(Ordering::SeqCst) {
            let _ = std::fs::write(&journal, [0u8; 64]);
            std::thread::yield_now();
            let _ = std::fs::remove_file(&journal);
        });
        let bad: Vec<String> = (0..1500).filter_map(|_| { copier.forget(None); copier.local_copy(&path).err() }).collect();
        end.store(true, Ordering::SeqCst);
        assert!(bad.is_empty(), "{} 回 失敗: {}", bad.len(), bad[0]);
    });
}
