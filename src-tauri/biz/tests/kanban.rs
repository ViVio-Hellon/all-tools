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
