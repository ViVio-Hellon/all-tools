//! 手元DB へ書く・控え(LocalBackup)とそろえるのが、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use alltools_biz::nippou::{ask, store::raw};
use chrono::NaiveDateTime;
use common::*;
use rusqlite::Connection;
use serde_json::{json, Value as J};

/// DB の表ぜんぶ(見本の `hand_rows` と同じ形)
fn dump(path: &Path) -> J {
    if !path.exists() {
        return json!({});
    }
    let conn = Connection::open(path).unwrap();
    let tables: Vec<(String, String)> = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table' AND name<>'sqlite_sequence'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    tables.into_iter().map(|(name, sql)| {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")).unwrap();
        let width = st.column_count();
        let mut rows: Vec<Vec<J>> = st.query_map([], |r| (0..width).map(|i| Ok(enc(&raw(r.get_ref(i)?)))).collect()).unwrap().map(Result::unwrap).collect();
        if name == "backup_pending" {
            rows.iter_mut().for_each(|r| r[4] = json!(s(&r[4]).split('#').next()));
        }
        (name, json!([sql.split_whitespace().collect::<Vec<_>>().join(" "), width, rows]))
    }).collect::<serde_json::Map<_, _>>().into()
}

struct Place {
    temp: Temp,
}

impl Place {
    fn new(g: &J) -> Self {
        let temp = Temp::new("hand");
        for n in [1, 2] {
            let conn = make_tables(&temp.0.join(format!("手元{n}.db")), &g["schema"], &json!({}));
            conn.pragma_update(None, "user_version", 1).unwrap();
        }
        std::fs::create_dir(temp.0.join("控え")).unwrap();
        Self { temp }
    }
    fn hand(&self, pc: &J) -> PathBuf {
        self.temp.0.join(format!("手元{pc}.db"))
    }
    fn backup(&self) -> PathBuf {
        ["控え", "LocalBackup", "HVC", "日報入力データ.sqlite3"].iter().fold(self.temp.0.clone(), |p, n| p.join(n))
    }
    fn ask(&self, what: &str, given: &J, pc: &J, now: &J) -> Result<J, String> {
        let mut given = plain(given);
        given["places"] = json!([self.hand(pc)]);
        if !given["base"].is_null() {
            given["base"] = json!([self.temp.0.join("控え")]);
        }
        ask(what, &given, s(now).parse::<NaiveDateTime>().unwrap())
    }
}

/// Python の側が、答えから作るもの
fn told(what: &str, act: &str, got: Result<J, String>) -> (J, J, J) {
    let got = match got {
        Err(e) => return (json!({"err": e}), json!([]), json!([])),
        Ok(got) => got,
    };
    if what == "hand" {
        let shown = match act {
            "save" | "again" => json!([got["saved_at"], got["dirty"], got["test"]]),
            _ => got,
        };
        return (shown, json!([]), json!([]));
    }
    let keys = |name: &str| list(&got[name]).iter().map(J::to_string).collect::<BTreeSet<_>>();
    let back = |k: BTreeSet<String>| k.iter().map(|t| serde_json::from_str(t).unwrap()).collect::<Vec<J>>();
    let (shifts, lost) = (keys("shifts"), keys("lost"));
    let changed: BTreeSet<_> = shifts.union(&lost).cloned().collect();
    let csv = match what {
        "backup_import" => BTreeSet::new(),
        "backup_pull" if got["first"] == true => lost,
        _ => changed.clone(),
    };
    let called = !(what == "backup_pull" && !got["error"].as_str().unwrap().is_empty()) && !(what == "backup_import" && shifts.is_empty());
    let settled = if called { json!([[back(changed), back(csv)]]) } else { json!([]) };
    let mut shown = ["written", "removed", "pulled", "adopted", "pending", "error"].iter().map(|n| (n.to_string(), got[*n].clone())).collect::<serde_json::Map<_, _>>();
    if what == "backup_import" {
        shown["pending"] = json!(0);                       // 呼出の知らせには、待ちの数を出さない
    }
    (shown.into(), settled, got["replaced"].clone())
}

#[test]
fn 手元と控えが全件同じ() {
    let g = golden("日5_手元.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let place = Place::new(&g);
        let (kind, backup) = (s(&scene["kind"]), place.backup());
        if kind != "ふつう" {
            std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        }
        match kind {
            "壊れ" => std::fs::write(&backup, vec![b'x'; 5000]).unwrap(),
            "空" => std::fs::write(&backup, b"").unwrap(),
            "前の版" => {
                build_db(&backup, &scene["first"]);
                Connection::open(&backup).unwrap().pragma_update(None, "user_version", 1).unwrap();
            }
            _ => {}
        }
        let empty = dump(&place.hand(&json!(1)));
        let mut want = [empty.clone(), empty, scene["first"].clone()];
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let (act, what) = (s(&step["act"]), s(&step["what"]));
            let at = || format!("場面{n}({kind}) {i} PC-{} {act} {}", step["pc"], step["given"]);
            let (shown, settled, replaced) = told(what, act, place.ask(what, &step["given"], &step["pc"], &step["now"]));
            d.same(at, &step["told"], &placed(&shown, &place.temp.0));
            if step["told"]["err"].is_null() && what != "hand" {
                d.same(|| at() + " 直", &step["settled"], &settled);
                d.same(|| at() + " 置き換え", &step["replaced"], &replaced);
            }
            let found = [dump(&place.hand(&json!(1))), dump(&place.hand(&json!(2))), if matches!(kind, "壊れ" | "空") { json!({}) } else { dump(&backup) }];
            for (k, name) in ["手元1", "手元2", "控え"].iter().enumerate() {
                // 見本にあるのは、変わった表だけ。前にもあった表は、行だけ
                for (table, rows) in step["after"][k].as_object().unwrap() {
                    match want[k].get_mut(table) {
                        Some(old) => old[2] = rows.clone(),
                        None => want[k][table] = rows.clone(),
                    }
                }
                d.same(|| at() + " " + name, &want[k], &found[k]);
            }
        }
    }
    d.end("日5 手元DB へ書く・控えとそろえる");
}

fn page(page: i64, lot: &str) -> J {
    json!({"act": "save", "pc": "PC-1", "mode": false, "test": null, "head": {"report_date": "2026年8月1日", "line": "HVC", "shift": "1直", "page": page, "worker": "人1"}, "rows": [{"row_no": 1, "lot": lot}]})
}

fn count(path: &Path, sql: &str) -> i64 {
    Connection::open(path).unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
}

const NOW: &str = "2026-08-01T09:00:00";

/// 2台が同時に写しても、両方のページが残り、もう一度写しても増えない
#[test]
fn 二台が同時に控えへ写しても失わない() {
    let g = golden("日5_手元.json");
    let place = Arc::new(Place::new(&g));
    let (one, gate) = (json!(1), Arc::new(Barrier::new(2)));
    let flush = json!({"base": [], "files": {"HVC": "LocalBackup/HVC/日報入力データ.sqlite3"}, "editing": null, "pc": "PC-1"});
    for (pc, n) in [(1, 1), (2, 2)] {
        place.ask("hand", &page(n, "A"), &json!(pc), &json!(NOW)).unwrap();
    }
    let both: Vec<_> = [1, 2].into_iter().map(|pc| {
        let (place, gate, flush) = (place.clone(), gate.clone(), flush.clone());
        std::thread::spawn(move || {
            gate.wait();
            place.ask("backup_flush", &flush, &json!(pc), &json!(NOW)).unwrap()
        })
    }).collect();
    // もう1台が控えを作っている最中に当たったら、断りを返して待ちに残る。次の回に写る(1分ごとのやり直しと同じ)
    // 断りの文は、表を作る途中で当たると「開けません: database is locked」、ファイルを作る途中で当たると「少しして自動でやり直します」(Python も同じ)
    let both: Vec<J> = both.into_iter().map(|done| done.join().unwrap()).collect();
    for (pc, got) in (1..).zip(both) {
        if got["error"] != "" {
            assert!(got["pending"] == 1 && ["少しして自動でやり直します", "を開けません: database is locked"].iter().any(|end| s(&got["error"]).ends_with(end)), "{got}");
            let again = place.ask("backup_flush", &flush, &json!(pc), &json!(NOW)).unwrap();
            assert_eq!((s(&again["error"]), &again["pending"]), ("", &json!(0)), "{again}");
        } else {
            assert_eq!(got["pending"], 0);
        }
    }
    assert_eq!(count(&place.backup(), "SELECT COUNT(*) FROM daily_header"), 2);
    place.ask("hand", &json!({"act": "queue", "keys": [["2026年8月1日", "HVC", "1直", 1]]}), &one, &json!(NOW)).unwrap();
    place.ask("backup_flush", &flush, &one, &json!(NOW)).unwrap();
    assert_eq!(count(&place.backup(), "SELECT COUNT(*) FROM daily_detail"), 2);
}

/// 保存の途中で失敗したら、前のページがそのまま残る
#[test]
fn 保存の途中で失敗したら前の中身が残る() {
    let g = golden("日5_手元.json");
    let place = Place::new(&g);
    let (one, now) = (json!(1), json!(NOW));
    place.ask("hand", &page(1, "前"), &one, &now).unwrap();
    let before = dump(&place.hand(&one));
    let mut twice = page(1, "後");
    twice["rows"] = json!([{"row_no": 1, "lot": "後"}, {"row_no": 1, "lot": "同じ行"}]);
    assert!(place.ask("hand", &twice, &one, &now).unwrap_err().contains("UNIQUE"));
    assert_eq!(before, dump(&place.hand(&one)));
}
