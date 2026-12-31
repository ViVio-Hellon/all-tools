//! 看板: 状態の決まり・管理番号・出来事・案内が、Python と同じ答えを出すか
#![allow(non_snake_case)]
mod common;

use alltools_biz::kanban::closed_day::notice;
use alltools_biz::kanban::models::*;
use alltools_biz::kanban::report::{self, Kind};
use alltools_biz::kanban::{events, keys, lines, state, stats};
use alltools_biz::pyjson::dumps;
use alltools_biz::pynum::Value;
use alltools_biz::sqlite_toolkit::Row;
use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, Timelike};
use common::*;
use serde_json::{json, Value as J};
use sha2::Digest;

fn now() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 7, 14).unwrap().and_hms_opt(9, 5, 3).unwrap()
}

fn item(marks: &J) -> KanbanItem {
    let t = |i: usize| s(&marks[i]).to_string();
    KanbanItem {
        line: "LVC".into(), mgmt_no: "1".into(), want: t(0), unwant: "〇".into(), ordered_at: "2026/7/1 8:00".into(), shipped: t(1), confirmed_at: "x".into(),
        permanent: t(3), hold: t(2), hold_at: "y".into(), rev: 1, ..KanbanItem::default()
    }
}

fn move_of(m: &Result<Changes, Refused>) -> J {
    match m {
        Ok(c) => json!(c),
        Err(e) => json!({"err": e.to_string(), "kind": if matches!(e, Refused::CancelledWhileShipping) { "CancelledWhileShippingError" } else { "OrderMissingError" }}),
    }
}

fn strings(v: &J) -> Vec<String> {
    list(v).iter().map(|x| s(x).to_string()).collect()
}

#[test]
fn 状態の決まりと管理番号と案内が全件同じ() {
    let g = golden("看1_決まり.json");
    let mut d = Diff::default();
    let master: Vec<J> = lines::LINE_MASTER.iter()
        .map(|l| json!([l.code, l.display_name, l.warehouse_target, l.shipping_disabled, lines::table_name_for(l.code)])).collect();
    d.same(|| "ラインの表".into(), &g["lines"], &json!(master));
    d.same(|| "知らないライン".into(), &g["unknown"], &json!(lines::display_name("無い")));
    d.same(|| "画面へ渡す形".into(), &g["screen"], &state::for_screen());
    let initial: Vec<J> = state::STATE_COLUMNS.iter().map(|c| json!([c, state::initial(c)])).collect();
    d.same(|| "新しい看板".into(), &g["initial"], &json!(initial));
    d.same(|| "出来事の種類".into(), &g["kinds"], &json!(events::ALL_KINDS));
    d.same(|| "書く日時".into(), &g["now"], &json!(now_string(now())));
    for row in list(&g["items"]) {
        let it = item(&row[0]);
        let flags = json!([it.is_ordered(), it.is_shipped(), it.is_non_permanent(), it.is_held(), it.needs_shipping(), it.is_cancelled_while_shipping(), it.is_delivered_candidate()]);
        d.same(|| format!("{} の判定", row[0]), &row[1], &flags);
        let moves = [order_button_changes(&it, false, now()), order_button_changes(&it, true, now()), ship_button_changes(&it, now()), hold_button_changes(&it, now()),
                     Ok(acknowledge_cancelled_shipping_changes(&it)), Ok(batch_reset_changes()), Ok(batch_ship_changes(&it, now()))];
        for (i, m) in moves.iter().enumerate() {
            d.same(|| format!("{} の操作{i}", row[0]), &row[2][i], &move_of(m));
            let after = m.as_ref().map_or(J::Null, |c| {
                let n = it.with_changes(c);
                json!([events::classify(&it, c), [n.want, n.unwant, n.ordered_at, n.shipped, n.confirmed_at, n.permanent, n.hold, n.hold_at]])
            });
            d.same(|| format!("{} の操作{i}のあと", row[0]), &row[3][i], &after);
        }
        let get = |c: &str| -> Value {
            match c {
                lines::COL_WANT => it.want.as_str().into(),
                lines::COL_SHIPPED => it.shipped.as_str().into(),
                lines::COL_HOLD => it.hold.as_str().into(),
                _ => Value::Null,
            }
        };
        d.same(|| format!("{} の動いている理由", row[0]), &json!([row[4], row[5], row[6]]), &json!([state::active_labels(get, false), state::active_labels(get, true), state::is_active(get)]));
    }
    for c in list(&g["changes"]) {
        let given: Changes = list(&c[1]).iter().map(|p| (["want", "shipped", "hold"].into_iter().find(|n| p[0] == *n).unwrap(), s(&p[1]).into())).collect();
        d.same(|| format!("出来事 {c}"), &c[2], &json!(events::classify(&item(&c[0]), &given)));
    }
    for t in list(&g["times"]) {
        let got = parse_datetime(s(&t[0])).map(|t| [t.year() as u32, t.month(), t.day(), t.hour(), t.minute(), t.second()]);
        d.same(|| format!("日時 {t}"), &json!([t[1], t[2]]), &json!([got, format_display_time(s(&t[0]))]));
    }
    for n in list(&g["norms"]) {
        d.same(|| format!("番号 {n}"), &n[1], &json!(keys::normalize(&value(&n[0]))));
    }
    for n in list(&g["sames"]) {
        d.same(|| format!("同じ番号 {n}"), &n[2], &json!(keys::same(&value(&n[0]), &value(&n[1]))));
    }
    for p in list(&g["pairs"]) {
        let (pairs, unclear) = keys::pair(&strings(&p[0]), &strings(&p[1]));
        let mut unclear: Vec<_> = unclear.into_iter().collect();
        unclear.sort();
        d.same(|| format!("結び付け {p}"), &json!([p[2], p[3]]), &json!([pairs, unclear]));
    }
    let first: NaiveDate = s(&g["days"][0]).parse().unwrap();
    let got: Vec<J> = (0..g["days"][1].as_u64().unwrap()).map(|n| first + Days::new(n)).map(|day| (day, notice(day)))
        .filter(|(_, t)| !t.is_empty()).map(|(day, t)| json!([day.to_string(), t])).collect();
    d.same(|| "案内の出る日の数".into(), &json!(list(&g["notices"]).len()), &json!(got.len()));
    for (a, b) in list(&g["notices"]).iter().zip(&got) {
        d.same(|| "案内".into(), a, b);
    }
    d.end("看1 看板の決まり");
}

#[test]
fn 集計とCSVと帳票が全件同じ() {
    let g = golden("看2_集計.json");
    let mut d = Diff::default();
    for q in list(&g["quantities"]) {
        let (n, unit) = stats::parse_quantity(s(&q[0]));
        d.same(|| format!("数量 {q}"), &json!([q[1], q[2]]), &json!([n.map(f), unit]));
    }
    for m in list(&g["months"]) {
        d.same(|| format!("月 {m}"), &m[1], &json!(stats::parse_month(s(&m[0]))));
    }
    for m in list(&g["defaults"]) {
        d.same(|| format!("既定の期間 {m}"), &json!([m[1], m[2]]), &json!(stats::default_months(s(&m[0]).parse().unwrap(), 12)));
    }
    for (n, x) in list(&g["stats"]).iter().enumerate() {
        let rows: Vec<Row> = list(&x[0]).iter().map(|r| Row(r.as_object().unwrap().iter().map(|(k, v)| (k.clone(), value(v))).collect())).collect();
        let data = stats::Dataset {
            available: true, why: String::new(), events: stats::parse_events(&rows), history_rows: rows, history_path: "h".into(),
            totals: x[1].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_i64().unwrap())).collect(),
            comments: list(&x[2]).iter().map(|c| stats::Comment { at: s(&c[0]).parse().unwrap(), line: s(&c[1]).into(), mgmt_no: s(&c[2]).into(), side: s(&c[3]).into(), body: s(&c[4]).into() }).collect(),
        };
        let months = stats::months_between(s(&x[3][0]), s(&x[3][1]));
        d.same(|| format!("{n} の月"), &x[4], &json!(months));
        let (line, minutes) = (s(&x[5]), x[6].as_i64().unwrap());
        d.same(|| format!("{n} の画面 {} {}", x[5], x[6]), &x[7], &json!(dumps(&stats::view(&data, &months, line, minutes, now()))));
        for c in list(&x[8]) {
            let kind = s(&c[0]);
            d.same(|| format!("{n} の {kind}"), &json!([c[1], c[2]]), &json!([stats::csv_file_name(kind, &months, line), stats::build_csv(kind, &data, &months, line, minutes)]));
        }
    }
    let kinds: Vec<&str> = list(&g["stats"][0][8]).iter().map(|c| s(&c[0])).collect();
    d.same(|| "CSV の種類".into(), &json!(kinds), &json!(stats::CSV_KINDS.map(|(k, _)| k)));
    for (mode, found) in g["modes"].as_object().unwrap() {
        d.same(|| format!("{mode} の帳票"), found, &json!(Kind::of_mode(mode).iter().map(|k| k.name()).collect::<Vec<_>>()));
    }
    let sha = |t: String| json!(hex(&sha2::Sha256::digest(t)));
    for (n, p) in list(&g["papers"]).iter().enumerate() {
        let items: Vec<KanbanItem> = list(&p[3]).iter().map(|i| {
            let t = |n: usize| s(&i[n]).to_string();
            KanbanItem { material: t(0), size: t(1), want: t(2), shipped: t(3), hold: t(4), permanent: t(5), ordered_at: t(6), ..KanbanItem::default() }
        }).collect();
        let kind = Kind::find(s(&p[1])).unwrap();
        let doc = report::build(kind, s(&p[0]), &items, now());
        d.same(|| format!("帳票{n} の件数と幅"), &json!([p[4], p[5]]), &json!([doc.count(), report::widths_text(&doc)]));
        let html = doc.html(p[2] == true);
        d.same(|| format!("帳票{n}"), &p[6], &if s(&p[6]).len() == 64 { sha(html) } else { json!(html) });
        d.same(|| format!("帳票{n} の明細なし"), &p[7], &sha(report::empty_page(kind, s(&p[0]))));
    }
    d.end("看2 集計と帳票");
}

#[test]
fn 共有DBと記録を読む答えが全件同じ() {
    let g = golden("看2_読み方.json");
    let mut d = Diff::default();
    let tmp = Temp::new("kanban_reads");
    // 実行のたびに変わる場所と、道の区切りをそろえる
    let steady = |v: &J| {
        let place = tmp.0.display().to_string();
        let text = dumps(v).replace(&dumps(&json!(place)).trim_matches('"').to_string(), "<場所>");
        let mut out = String::new();
        for (i, part) in text.split("<場所>").enumerate() {
            let end = part.find(['"', ' ', ')']).unwrap_or(part.len());
            out += if i == 0 { "" } else { "<場所>" };
            out += &if i == 0 { part.to_string() } else { part[..end].replace("\\\\", "/").replace("\\n", "\u{1}").replace('\u{1}', "\\n") + &part[end..] };
        }
        serde_json::from_str::<J>(&out).unwrap()
    };
    let mut check = |name: &str, what: &str, args: &J, want: &[J], mut given: J| {
        given["args"] = args.clone();
        let got = alltools_biz::kanban::ask(what, &given, now()).unwrap_or_else(|e| json!({"err": e}));
        let (want_body, body) = if got["body"].is_object() || want[1] == "" { (serde_json::from_str(s(&want[2])).unwrap_or(want[2].clone()), steady(&got["body"])) } else { (want[2].clone(), got["text"].clone()) };
        d.same(|| format!("{name} {what} {args}"), &json!([want[0], want[1], want_body]), &json!([got["status"], got["name"].as_str().unwrap_or(""), body]));
    };
    for (n, case) in list(&g["stats"]).iter().enumerate() {
        let place = tmp.0.join(format!("d{n}"));
        std::fs::create_dir_all(&place).unwrap();
        for (file, made) in [("共有.sqlite3", &case[1]), ("履歴.sqlite3", &case[2])] {
            match made {
                J::Null => {}
                J::String(t) => std::fs::write(place.join(file), t).unwrap(),
                rows => make_db(&place.join(file), rows),
            }
        }
        let db = |file: &str| json!({"path": place.join(file).display().to_string(), "generation": 0});
        let given = json!({"minutes": 5, "busy_ms": 8000, "cache": tmp.0.join("cache").display().to_string(), "shared": db("共有.sqlite3"), "history": db("履歴.sqlite3")});
        for ask in list(&case[3]) {
            check(s(&case[0]), s(&ask[0]), &ask[1], &list(ask)[2..], given.clone());
        }
    }
    for (n, case) in list(&g["traces"]).iter().enumerate() {
        let place = tmp.0.join(format!("t{n}"));
        std::fs::create_dir_all(&place).unwrap();
        plant(&place, case[0].as_object().unwrap());
        let root = place.join("kanban").join("記録").display().to_string();
        for ask in list(&case[1]) {
            check(&format!("記録{n}"), s(&ask[0]), &ask[1], &list(ask)[2..], json!({"root": root, "reads": ["/無い場所", root], "me": "PC-1"}));
        }
    }
    d.end("看2 共有DBと記録の読み方");
}
