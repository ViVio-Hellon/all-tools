//! 暦1 カレンダー: 祝日・見せる範囲・印刷の1枚が、Python と1字も違わないか
#![allow(non_snake_case)]
mod common;

use alltools_biz::calendar::holiday::holiday_name;
use alltools_biz::calendar::print::clamp;
use alltools_biz::calendar::sources::Places;
use alltools_biz::calendar::view_rights::{allows, decide, fallback, Rights, FILE};
use alltools_biz::calendar::{Boot, Business};
use alltools_biz::pynum::{py_float, py_int};
use alltools_biz::sqlite_toolkit::Row;
use chrono::{Datelike, NaiveDate};
use common::*;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

fn shown(r: &Rights) -> J {
    json!([r.rest, r.comment, r.choose, r.origin])
}

#[test]
fn 祝日と年月の収め方が全件同じ() {
    let g = golden("暦1_印刷.json");
    let mut found = Vec::new();
    let mut day = NaiveDate::from_ymd_opt(1946, 1, 1).unwrap();
    while day.year() < 2156 {
        let name = holiday_name(day);
        if !name.is_empty() {
            found.push(json!([day.to_string(), name]));
        }
        day = day.succ_opt().unwrap();
    }
    let mut d = Diff::default();
    d.same(|| "祝日の数".into(), &json!(list(&g["holidays"]).len()), &json!(found.len()));
    for (want, got) in list(&g["holidays"]).iter().zip(&found) {
        d.same(|| "祝日".into(), want, got);
    }
    for m in list(&g["months"]) {
        let (y, n) = clamp(m[0].as_i64().unwrap(), m[1].as_i64().unwrap());
        d.same(|| format!("年月 {m}"), &json!([m[2], m[3]]), &json!([y, n]));
    }
    for i in list(&g["ints"]) {
        d.same(|| format!("整数 {}", i[0]), &i[1], &json!(py_int(s(&i[0]))));
        d.same(|| format!("小数 {}", i[0]), &i[2], &py_float(s(&i[0])).map_or(J::Null, f));
    }
    d.end("暦1 祝日");
}

#[test]
fn 見せる範囲が全件同じ() {
    let g = golden("暦1_印刷.json");
    let mut d = Diff::default();
    for a in list(&g["allows"]) {
        d.same(|| format!("見せるか {a}"), &a[3], &json!(allows(s(&a[0]), s(&a[1]), s(&a[2]))));
    }
    for c in list(&g["decided"]) {
        let got = match c[0].as_array() {
            None => fallback(s(&c[1])),
            Some(rows) => {
                let rows: Vec<Row> = rows.iter().map(|r| Row(list(r).iter().map(|p| (s(&p[0]).into(), cell(&p[1]))).collect())).collect();
                decide(&rows, s(&c[1]), s(&c[2]), s(&c[3]))
            }
        };
        d.same(|| format!("決まり {c}"), &c[4], &shown(&got));
    }
    d.end("暦1 見せる範囲");
}

/// 見本の値。小数はそのままの JSON で来る
fn cell(v: &J) -> alltools_biz::pynum::Value {
    match v.as_f64() {
        Some(f) if !v.is_i64() => alltools_biz::pynum::Value::Float(f),
        _ => value(v),
    }
}

#[test]
fn 印刷の1枚が1字も違わない() {
    let g = golden("暦1_印刷.json");
    let now = NaiveDate::from_ymd_opt(2026, 11, 9).unwrap().and_hms_opt(5, 7, 3).unwrap();
    let mut d = Diff::default();
    for p in list(&g["prints"]) {
        let root = Temp::new("biz_calendar");
        std::fs::create_dir(root.0.join("share")).unwrap();
        let mut all = vec![json!([s(&g["schema"][0])])];
        all.extend(list(&p["db"]).iter().cloned());
        make_db(&root.0.join("calendar.db"), &J::Array(all));
        make_db(&root.0.join("share/梱包資材マスタ.sqlite3"), &json!([["CREATE TABLE x (y)"]]));
        // 小数(1.0)も入る
        let conn = rusqlite::Connection::open(root.0.join("share").join(FILE)).unwrap();
        for st in list(&p["rights"]) {
            conn.execute(s(&st[0]), rusqlite::params_from_iter(list(st)[1..].iter().map(cell))).unwrap();
        }
        drop(conn);
        std::fs::write(root.0.join("settings.json"), p["settings"].to_string()).unwrap();
        let business = Business::new(Boot {
            homes: vec![root.0.join("無い"), root.0.clone()],
            backups: vec![],
            operator: String::new(),
            places: Places { app_dir: root.0.clone(), ..Places::default() },
            login: "user1".into(),
            pc: "PC-1".into(),
            version: "VER9.<9>".into(),
            ..Boot::default()
        });
        let html = business.print(p["year"].as_i64().unwrap(), p["month"].as_i64().unwrap(), now).unwrap();
        let want = s(&p["html"]);
        let part = if want.starts_with("<tbody>") { &html[html.find("<tbody>").unwrap()..html.find("<script>").unwrap()] } else { &html };
        d.same(|| format!("{}年{}月", p["year"], p["month"]), &p["html"], &json!(part));
        d.same(|| "全文の合計".into(), &p["sum"], &json!(hex(&Sha256::digest(&html))));
    }
    d.end("暦1 印刷");
}

#[test]
fn 置き場所の書き方() {
    let places = Places { app_dir: "/app/calendar".into(), home: "/home/x".into(), ..Places::default() };
    let to = |t: &str| places.resolve(t).map(|p| p.display().to_string());
    if !cfg!(windows) {
        assert_eq!(to(" \"/a/b\" ").as_deref(), Some("/a/b"));
        assert_eq!(to("data/../src").as_deref(), Some("/app/calendar/src"));
        assert_eq!(to("~/src").as_deref(), Some("/home/x/src"));
    }
    assert_eq!(to("\\\\サーバ\\共有").as_deref(), Some("\\\\サーバ\\共有"));
    assert_eq!(to(" \"\" "), None);
}

#[test]
fn 手元DBが無ければ作らずに理由を返す() {
    let root = Temp::new("biz_calendar_none");
    let business = Business::new(Boot { homes: vec![root.0.clone()], ..Boot::default() });
    let now = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
    assert!(business.print(2026, 1, now).unwrap_err().contains("手元DB"));
    assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 0);
}
