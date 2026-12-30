//! 土4 ログ・出来事の記録: Python の答えと全件同じか・書けないとき
#![allow(non_snake_case)]
mod common;

use alltools_biz::event_log::{self as ev, Ids, Record, Store};
use alltools_biz::log::Level;
use alltools_biz::text_log::{self, RotatingLog};
use alltools_biz::log_names as names;
use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use common::*;
use serde_json::{json, Map, Value as J};

fn at(t: &str) -> NaiveDateTime {
    ev::parse_at(t).unwrap_or_else(|| panic!("時刻ではありません: {t}"))
}
fn day() -> NaiveDateTime {
    at("2026-12-03T04:05:06.789")
}
fn rec(v: &J) -> &Record {
    v.as_object().unwrap()
}

#[test]
fn 名前と日付が全件同じ() {
    let g = golden("土4_ログ.json");
    let mut d = Diff::default();
    for r in list(&g["named"]) {
        let t = s(&r[0]);
        let got = json!([t, names::safe(t), names::text_log_name(t), names::launch_log_name("launcher.log", t), names::launch_log_name("guard.log", t),
                         names::launch_log_name("ほか.log", t), names::event_name(day().date(), t), names::note_name(t)]);
        d.same(|| format!("名前 {t}"), r, &got);
    }
    for r in list(&g["dates"]) {
        d.same(|| format!("日付 {}", r[0]), &r[1], &json!(names::event_date(s(&r[0])).map(|d| d.to_string())));
    }
    d.same(|| "書き出しの名前".into(), &g["export"], &json!(names::export_name(day())));
    d.end("土4 名前と日付");
}

#[test]
fn 動作の記録が1バイトも違わない() {
    let g = golden("土4_ログ.json");
    let mut d = Diff::default();
    for (n, t) in list(&g["texts"]).iter().enumerate() {
        let root = Temp::new("biz_text");
        // Windows は行の終わりが1字ふえるが、送る場所は Python も同じ数え方(中身の長さ)で決まる
        let log = RotatingLog::new(&root.0.join("a.log"), t[0].as_u64().unwrap(), t[1].as_u64().unwrap() as u32);
        for l in list(&t[2]) {
            let level = [Level::Debug, Level::Info, Level::Warning, Level::Error].into_iter().find(|x| x.name() == s(&l[1])).unwrap();
            log.write(&text_log::line(at(s(&l[0])), level, s(&l[2]), s(&l[3]))).unwrap();
        }
        if cfg!(windows) && n != 2 {
            continue;                                   // 送る場所が行の終わりの分だけずれる
        }
        d.same(|| format!("記録 {n}"), &t[3], &json!(tree(&root.0)));
    }
    d.end("土4 動作の記録");
}

#[test]
fn 出来事の決まりが全件同じ() {
    let g = golden("土4_ログ.json");
    let mut d = Diff::default();
    for c in list(&g["calls"]) {
        let (m, u) = (s(&c[0]), s(&c[1]));
        let keep: Vec<bool> = [200, 404, 500].iter().flat_map(|st| [false, true].map(|q| ev::should_record(m, u, *st, q))).collect();
        d.same(|| format!("呼び名 {m} {u}"), &json!([c[2], c[3]]), &json!([ev::label_of(m, u), keep]));
    }
    for l in list(&g["labels"]) {
        d.same(|| format!("呼び名 {l}"), &l[3], &json!(ev::request_label(s(&l[0]), s(&l[1]), &l[2])));
    }
    for i in list(&g["inputs"]) {
        let got = ev::summarize_input(&i[0]);
        d.same(|| format!("送った中身 {}", i[0]), &i[1], &J::Object(got.clone()));
        assert_eq!(rec(&i[1]).keys().collect::<Vec<_>>(), got.keys().collect::<Vec<_>>(), "並び {}", i[0]);
    }
    for v in list(&g["status"]) {
        d.same(|| format!("応答 {v}"), &v[1], &json!(ev::kind_of_status(v[0].as_i64().unwrap())));
    }
    for k in list(&g["keys"]) {
        let a = &k[0];
        d.same(|| format!("直 {a}"), &k[1], &json!(ev::key_text(a[0].as_bool().unwrap(), s(&a[1]), s(&a[2]), s(&a[3]), &a[4])));
    }
    for b in list(&g["raws"]) {
        d.same(|| format!("なぜ {}", b[0]), &b[1], &J::Object(ev::clean_analysis(rec(&b[0]))));
    }
    for t in list(&g["times"]) {
        let show = |t: NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
        let want = t[1].as_str().map(|w| show(at(w)));
        d.same(|| format!("時刻 {}", t[0]), &json!(want), &json!(ev::parse_at(s(&t[0])).map(show)));
    }
    for i in list(&g["ids"]) {
        let (mut order, ids) = (list(&i[0]).iter().map(|n| n.as_u64().unwrap() as usize), Ids::default());
        for want in list(&i[1]) {
            let kind = match s(want).chars().next() { Some('E') => "error", Some('O') => "op", _ => "無い" };
            d.same(|| format!("番号 {want}"), want, &json!(ids.new_id(kind, day(), |_| order.next().unwrap())));
        }
        assert_eq!(order.next(), None, "乱数を引く回数が違います");
    }

    let events = list(&g["events"]);
    let made: Vec<Record> = events.iter().map(|e| {
        let got = ev::make(s(&e[0]), at(s(&e[1])), s(&e[2]).into(), rec(&e[3]));
        d.same(|| format!("1件 {}", e[3]), &e[4], &J::Object(got.clone()));
        assert_eq!(rec(&e[4]).keys().collect::<Vec<_>>(), got.keys().collect::<Vec<_>>());
        got
    }).collect();
    for (i, (r, want)) in made.iter().zip(list(&g["each"])).enumerate() {
        let note = want[0].as_object();
        let steps = ev::timeline(&made[i.saturating_sub(20)..(i + 20).min(made.len())], r);
        let ids: Vec<&J> = steps.iter().map(|x| &x["id"]).collect();
        let got = json!([want[0], ids, ev::step_text(r), ev::headline(r), ev::why_hint(r), ev::sheet(r, &steps, note), ev::csv_row(r, note), ev::list_row(r, note)]);
        for n in 0..8 {
            d.same(|| format!("見せ方 {n} {}", events[i][4]), &want[n], &got[n]);
        }
    }
    for x in list(&g["selects"]) {
        let ids: Vec<&J> = ev::select(&made, s(&x[0]), s(&x[1]), s(&x[2]), x[3].as_u64().unwrap() as usize).iter().map(|r| &r["id"]).collect();
        d.same(|| format!("一覧 {} {} {} {}", x[0], x[1], x[2], x[3]), &x[4], &json!(ids));
    }
    d.end("土4 出来事の決まり");
}

#[test]
fn 出来事の置き場所と読み書きが全件同じ() {
    let g = golden("土4_ログ.json");
    let mut d = Diff::default();
    let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
    for (n, x) in list(&g["stores"]).iter().enumerate() {
        let root = Temp::new("biz_event");
        plant(&root.0, rec(&x[0]));
        let store = Store::new(&root.0.join("共有"), &root.0.join("手元"), "PC 01");
        for r in list(&x[1]) {
            store.record(rec(r), day()).unwrap();
        }
        for w in list(&x[2]) {
            store.save_analysis(s(&w[0]), rec(&w[1]), day()).unwrap();
        }
        let files = tree(&root.0);
        let whole = store.load(today - TimeDelta::days(1), today);
        let (mut kept, found) = (store.analyses(), store.find(s(&x[1][0]["id"]), today).0);
        let mut notes: Vec<String> = kept.keys().cloned().collect();
        notes.sort();
        store.export_csv(&whole.iter().collect::<Vec<_>>(), &kept, day()).unwrap();
        let csv: Map<String, J> = tree(&root.0).into_iter().filter(|(k, _)| !files.contains_key(k)).collect();
        let errors = store.open_errors(2, today);
        kept.clear();
        let gone = store.purge(today);
        let got = json!({"fell": !store.problem().is_empty(), "files": files, "loaded": whole.iter().map(|r| r.get("id")).collect::<Vec<_>>(),
                         "errors": errors, "found": found, "notes": notes, "csv": csv, "gone": gone,
                         "left": tree(&root.0).into_keys().collect::<Vec<_>>(), "terminals": ev::terminals(&whole)});
        for (key, want) in rec(&x[3]) {
            d.same(|| format!("置き場所 {n} {key}"), want, &got[key]);
        }
    }
    let id = |t: &str| ev::date_from_id(t, today).map(|d| d.to_string());
    assert_eq!(id("E1204-0800-ABC").as_deref(), Some("2026-12-04"));
    assert_eq!(id("E1205-0800-ABC").as_deref(), Some("2025-12-05"), "先の日付なら去年");
    assert_eq!((id("E1305-0800-ABC"), id("1205"), id("e1205-")), (None, None, None));
    d.end("土4 出来事の読み書き");
}
