//! 日報入力の計算が、Python と同じか
#![allow(non_snake_case)]
mod common;

use std::collections::BTreeMap;
use std::path::Path;

use alltools_biz::nippou::entry::{dec::Dec, fields, split, times, Fields};
use alltools_biz::nippou::{ask, store::raw};
use common::*;
use rusqlite::Connection;
use serde_json::{json, Value as J};

fn int(v: &J) -> i64 {
    v.as_i64().unwrap()
}

fn rows(list_: &J) -> Vec<Fields> {
    list(list_).iter().map(fields).collect()
}

fn problem(p: &times::Problem) -> J {
    json!([p.row, p.reason, p.message, p.field])
}

fn plan(found: &Result<split::Plan, String>) -> J {
    match found {
        Ok(p) => json!({"ok": true, "slots": p.slots, "message": "", "step": p.step, "breaks": p.break_indexes, "pinned": p.pinned}),
        Err(why) => json!({"ok": false, "slots": [], "message": why, "step": 0, "breaks": [], "pinned": []}),
    }
}

#[test]
fn 作業時間と割り振りが全件同じ() {
    let g = golden("日5_割り振り.json");
    let mut d = Diff::default();
    for st in list(&g["stamps"]) {
        let (h, m) = times::stamp(int(&st[0]) as u32, int(&st[1]) as u32);
        d.same(|| format!("打刻 {st}"), &json!([st[2], st[3]]), &json!([h, m]));
    }
    for (n, c) in list(&g["cases"]).iter().enumerate() {
        let at = |what: &str| format!("{n} {what}");
        let rows = rows(&c["rows"]);
        let numbered: BTreeMap<i64, Fields> = (1..).zip(rows.iter().cloned()).collect();
        let done = times::compute(&numbered, int(&c["limit"]));
        d.same(|| at("作業時間"), &json!([c["times"], c["problem"]]), &match &done {
            Ok(t) => json!([t, null]),
            Err(p) => json!([{}, problem(p)]),
        });
        d.same(|| at("直すところ"), &c["problems"], &times::problems(&numbered, int(&c["limit"])).iter().map(problem).collect());
        let clock: Vec<(String, String, String)> = c["clock"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(&v[0]).into(), s(&v[1]).into())).collect();
        d.same(|| at("直の長さ"), &c["length"], &json!(times::shift_limit(&clock, s(&c["shift"]), c["admin"] == true)));
        let p = &c["split"];
        let span = split::Span { shift_start: int(&p["start"]), shift_total: int(&p["total"]), start: int(&p["span"][0]), total: int(&p["span"][1]), from_start: p["from_start"] == true, window: p["window"].as_array().map(|w| (int(&w[0]), int(&w[1]))) };
        let chosen: Vec<usize> = list(&p["chosen"]).iter().map(|i| int(i) as usize).collect();
        let found = split::plan_breaks(&rows, &chosen, &span);
        d.same(|| at("休憩"), &json!([p["slots"], p["skip"], p["pins"], p["rests"]]), &json!([
            found.slots.iter().map(|b| json!([b.begin, b.end, b.at, b.length, b.present.len()])).collect::<Vec<_>>(), found.skip,
            found.pins.iter().map(|x| (x.0, x.1, x.2)).collect::<Vec<_>>(), found.rests.iter().map(|r| json!([r.index, r.minutes.float(), r.slot])).collect::<Vec<_>>()]));
        let mine: Vec<Fields> = chosen.iter().map(|i| rows[*i].clone()).collect();
        let before = p["before"].as_array().map(|b| (s(&b[0]), s(&b[1])));
        let kinds = split::lot_runs(&mine, before);
        d.same(|| at("変わり目"), &p["kinds"], &kinds.iter().map(|k| json!([k.lot, k.ex, k.change, k.vc_change])).collect());
        let factors = split::Factors::read(&p["factors"]);
        d.same(|| at("倍率"), &p["read"], &factors.json());
        let stops = split::stop_kinds(list(&p["reasons"]).iter().map(|r| (s(&r[0]), s(&r[1]))));
        let (weights, weighted) = split::pack_weights(&mine.iter().map(split::row_packs).collect::<Vec<Dec>>());
        let (weights, notes) = split::adjust_weights(&weights, &mine, &kinds, &factors, &stops);
        d.same(|| at("重み"), &json!([p["weights"], p["weighted"], p["notes"]]), &json!([weights.iter().map(Dec::to_string).collect::<Vec<_>>(), weighted, notes]));
        let costs: Vec<Dec> = mine.iter().map(times::stop_total).collect();
        let rests = if p["with_rests"] == true { found.skip.clone() } else { Vec::new() };
        let pins: Vec<_> = found.pins.iter().map(|x| (x.0, x.1, x.2)).collect();
        d.same(|| at("割り振り"), &p["plan"], &plan(&split::split(&costs, span.total, &rests, &weights, span.start, split::STEP)));
        d.same(|| at("割り振り(時刻つき)"), &p["pinned"], &plan(&split::split_pinned(&costs, span.total, &pins, &rests, &weights, span.start, split::STEP)));
        d.same(|| at("欄"), &json!([p["filled"], p["free"], p["clock"]]), &json!([rows.iter().map(split::is_filled).collect::<Vec<_>>(), rows.iter().map(split::free_slot).collect::<Vec<_>>(), split::clock(span.start, 777)]));
    }
    d.end("日5 作業時間と割り振り");
}

/// 手元DB の表(見本の `hand_rows` と同じ形の、行だけ)
fn rows_of(path: &Path, table: &str) -> J {
    let conn = Connection::open(path).unwrap();
    let mut st = conn.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid")).unwrap();
    let width = st.column_count();
    let mut rows: Vec<Vec<J>> = st.query_map([], |r| (0..width).map(|i| Ok(enc(&raw(r.get_ref(i)?)))).collect()).unwrap().map(Result::unwrap).collect();
    if table == "backup_pending" {
        rows.iter_mut().for_each(|r| r[4] = json!(s(&r[4]).split('#').next()));
    }
    json!(rows)
}

fn factor_told(given: &J, got: &J) -> J {
    if given["act"] == "following" {
        return got.clone();
    }
    let (counts, lots, cleared) = (got["counts"] == true, &got["lots"], list(&got["cleared"]));
    let coefficient = format!("{:.1}", got["coefficient"].as_f64().unwrap());
    let mut message = format!("ﾛｯﾄ数 {lots}");
    if counts {
        message += &format!(" / 係数Lot数 {coefficient}");
    }
    if !cleared.is_empty() {
        message += &format!("(前の直から続き {}件は数えません)", cleared.len());
    }
    let applied = got["applied"] == true;
    json!([{"applied": applied, "lot_count": lots.to_string(), "coefficient": if counts { coefficient } else { String::new() }, "cleared_lots": cleared, "message": if applied { message } else { String::new() }, "pages": got["pages"], "written": got["written"]}, got["pages"], got["written"]])
}

#[test]
fn 直の検査と係数が全件同じ() {
    let g = golden("日5_直.json");
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("entry");
        let hand = temp.0.join("手元.db");
        for (name, path) in [("手元", &hand), ("控え", &temp.0.join("控え.db"))] {
            build_db(path, &scene["tables"][name]);
            Connection::open(path).unwrap().pragma_update(None, "user_version", 1).unwrap();
        }
        std::fs::write(temp.0.join("壊れ.db"), [b'x'; 5000]).unwrap();
        let mut want: BTreeMap<String, J> = scene["tables"]["手元"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v[2].clone())).collect();
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let at = || format!("場面{n} {i} {} {}", step["act"], step["given"]);
            if let Some(what) = step["what"].as_str() {
                let mut given = plain(&step["given"]);
                given["places"] = json!([hand]);
                for path in given["backup"].as_array_mut().into_iter().flatten() {
                    *path = json!(s(path).replace("<場所>", &temp.0.to_string_lossy()));
                }
                let got = ask(what, &given, s(&scene["now"]).parse().unwrap());
                let told = said(got, |v| if what == "factor" { factor_told(&given, &v) } else { v });
                d.same(at, &step["told"], &enc_all(&told));
            }
            for (table, rows) in step["after"].as_object().unwrap() {
                want.insert(table.clone(), rows.clone());
            }
            for (table, rows) in &want {
                d.same(|| at() + " 表 " + table, rows, &rows_of(&hand, table));
            }
        }
    }
    d.end("日5 直の検査と係数");
}

/// 表の中身を、見本のとおりに入れ替える
fn refill(path: &Path, table: &str, rows: &J) {
    let mut conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute(&format!("DELETE FROM \"{table}\""), []).unwrap();
    for row in list(rows) {
        let marks = vec!["?"; list(row).len()].join(",");
        tx.execute(&format!("INSERT INTO \"{table}\" VALUES ({marks})"), rusqlite::params_from_iter(list(row).iter().map(value))).unwrap();
    }
    tx.commit().unwrap();
}

/// 画面の要求1つの答え(続けて受け取った中身を、状態に入れたもの)
fn screen_told(given: &J, answer: &J) -> J {
    let mut told = serde_json::Map::new();
    for name in ["status", "body", "go"] {
        if let Some(v) = answer.get(name) {
            told.insert(name.into(), v.clone());
        }
    }
    let (ctx, changed) = (&given["ctx"], &answer["ctx"]);
    let mut now = json!({"line": ctx["line"], "maru_sub": ctx["maru_sub"], "anchor": ctx["anchor"], "recall": ctx["recall"]});
    if let Some(anchor) = changed.get("anchor") {
        now["anchor"] = anchor.clone();
    }
    if changed.get("recall").is_some() {
        now["recall"] = json!({"active": false, "report_date": "", "line": "", "shift": "", "page": 1, "was_current": false});
    }
    if changed["return_line"] == true {
        now["line"] = ctx["terminal_line"].clone();
        now["maru_sub"] = ctx["terminal_maru_sub"].clone();
    }
    let mut gate: Vec<J> = list(&given["told"]).to_vec();
    if let Some(key) = changed.get("told").filter(|k| !gate.contains(k)) {
        gate.push(key.clone());
    }
    json!({"told": told, "ctx": now, "gate": gate, "pressed": answer.get("pressed").cloned().unwrap_or_else(|| json!([]))})
}

#[test]
fn 入力の画面の答えは_Python_と同じ() {
    compare("日5_画面.json", "日5 入力の画面");
}

#[test]
fn ロットの自動入力と全停入力が_Python_と同じ() {
    compare("日5_自動.json", "日5 ロットの自動入力・全停入力・よく使う・自動の割り振り");
}

/// 仕掛などのファイルを、見本のとおりに作る
fn plant_files(root: &Path, files: &J) {
    for (name, tables) in files.as_object().unwrap() {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if tables == "壊れた" { std::fs::write(&path, vec![b'x'; 3000]).unwrap() } else { build_db(&path, tables) }
    }
    std::fs::create_dir_all(root.join("写し")).unwrap();
}

/// `<場所>` を、いま試す場所に
fn at_place(v: &J, root: &Path) -> J {
    match v {
        J::String(t) => json!(t.replace("<場所>", &root.to_string_lossy())),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), at_place(x, root))).collect()),
        J::Array(a) => a.iter().map(|x| at_place(x, root)).collect(),
        v => v.clone(),
    }
}

/// 自動の割り振りの答えから、記録だけに使うものを除く
fn without_log(mut told: J) -> J {
    for name in ["count", "span"] {
        told.pointer_mut("/told/go").and_then(J::as_object_mut).map(|go| go.remove(name));
    }
    told
}

fn compare(name: &str, title: &str) {
    let g = golden(name);
    let mut d = Diff::default();
    for (n, scene) in list(&g["scenes"]).iter().enumerate() {
        let temp = Temp::new("screen");
        let (hand, late) = (temp.0.join("手元.db"), temp.0.join("放置.json"));
        build_db(&hand, &scene["tables"]);
        Connection::open(&hand).unwrap().pragma_update(None, "user_version", 1).unwrap();
        if scene["files"].is_object() {
            plant_files(&temp.0, &scene["files"]);
        }
        for (i, step) in list(&scene["steps"]).iter().enumerate() {
            let at = || format!("場面{n} {i} {} {}", step["given"]["act"], step["now"]);
            let put = |given: &J| {
                let mut given = at_place(&plain(given), &temp.0);
                given["places"] = json!([hand]);
                given["overdue"] = json!(late);
                given
            };
            let _ = std::fs::remove_file(&late);
            for (table, rows) in step["before"].as_object().into_iter().flatten() {
                refill(&hand, table, rows);
            }
            let given = put(&step["given"]);
            let got = ask("entry", &given, s(&step["now"]).parse().unwrap());
            let told = said(got, |v| screen_told(&given, &v));
            let told = no_place(&if given["act"] == "auto" { without_log(told) } else { told }, &temp.0);
            let want = json!({"told": step["told"], "ctx": step["ctx"], "gate": step["gate"], "pressed": step["pressed"]});
            d.same(at, &want, &enc_all(&told));
            d.same(|| at() + " 放置", &step["overdue"], &std::fs::read_to_string(&late).map_or(J::Null, |t| json!(t)));
            for (table, rows) in step["after"].as_object().unwrap() {
                refill(&hand, table, rows);
            }
            for view in list(&step["views"]) {
                let got = ask("entry", &put(&view["given"]), s(&step["now"]).parse().unwrap());
                d.same(|| at() + " 済んだあとの画面", &view["told"], &enc_all(&said(got, |v| v["body"].clone())));
            }
        }
    }
    d.end(title);
}
