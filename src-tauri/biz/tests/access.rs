//! 土6 Access: 直接読む部分と、cscript で読み書きする部分が Python の答えと全件同じか
mod common;

use std::cell::RefCell;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alltools_biz::access_bridge::{self as ab, Done, NotRun, Runner, TextRow};
use alltools_biz::accdb::{self, Accdb, Broken, Cell};
use alltools_biz::{log, source_db::Copier};
use base64::Engine;
use common::*;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

fn cell(v: &Cell) -> String {
    match v {
        Cell::Null => "n".into(),
        Cell::Bool(b) => format!("B{}", u8::from(*b)),
        Cell::Int(i) => format!("i{i}"),
        Cell::Big(t) => format!("i{t}"),
        Cell::Float(v) if v.is_nan() => "fnan".into(),
        Cell::Float(v) => format!("f{}", hex(&v.to_be_bytes())),
        Cell::Text(t) => format!("t{t}"),
        Cell::Bytes(b) => format!("b{}", hex(b)),
        Cell::Date(d) => format!("d{}", d.format("%Y-%m-%d %H:%M:%S%.6f")),
    }
}

fn careful(r: accdb::Read<J>) -> J {
    match r {
        Ok(v) => v,
        Err(Broken::Shape(t)) => json!({"err": t.replace('\\', "/")}),
        Err(Broken::Cut(_)) => json!({"cut": true}),
        Err(Broken::Os(e)) => panic!("{e}"),
    }
}

fn sha(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn one(db: &Accdb, name: &str) -> accdb::Read<J> {
    let (columns, rows) = db.read_table(name)?;
    // 同じ名前の列は、始めの場所に、後の値が入る(Python の辞書)
    let mut order: Vec<usize> = Vec::new();
    for (i, c) in columns.iter().enumerate() {
        match order.iter_mut().find(|o| columns[**o].name == c.name) {
            Some(o) => *o = i,
            None => order.push(i),
        }
    }
    let rows: Vec<String> = rows.iter().map(|r| sha(&order.iter().map(|i| cell(&r[*i])).collect::<Vec<_>>().join("\u{1f}"))[..12].to_string()).collect();
    let shown = if rows.len() < 40 { json!(rows) } else { json!([rows.len(), sha(&rows.concat())]) };
    let columns: J = columns.iter().map(|c| json!([c.name, c.index, c.access_type, c.length, c.is_variable, c.is_auto_number, c.scale, c.category(), c.sqlite_type()])).collect();
    Ok(json!([db.defined_rows(name)?, columns, shown]))
}

fn whole(data: Vec<u8>) -> accdb::Read<J> {
    let db = Accdb::from_bytes("<場所>/見本.accdb", data)?;
    let each: J = db.table_names(true)?.iter().map(|n| json!([n, careful(one(&db, n))])).collect();
    Ok(json!([db.table_names(false)?, each, db.has_table("無い")?, careful(one(&db, "無い"))]))
}

#[test]
fn ファイルを直接読む() {
    let g = golden("土6_アクセス.json");
    let mut d = Diff::default();
    let file = |name: &str| -> Vec<u8> {
        if name == "sample" {
            return std::fs::read(repo().join("tools/calendar/tests/data/sample.accdb")).unwrap();
        }
        let raw = base64::engine::general_purpose::STANDARD.decode(s(&g["files"][name])).unwrap();
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out).unwrap();
        out
    };
    for r in list(&g["reads"]) {
        let mut data = file(s(&r[0]));
        for e in list(&r[1]) {
            data[e[0].as_u64().unwrap() as usize] = e[1].as_u64().unwrap() as u8;
        }
        data.truncate(r[2].as_u64().unwrap() as usize);
        d.same(|| format!("{} {} {}", r[0], r[1], r[2]), &r[3], &careful(whole(data)));
    }
    for r in list(&g["cells"]) {
        let (kind, scale) = (r[0].as_u64().unwrap() as u8, r[1].as_u64().unwrap() as u8);
        let got = match accdb::convert_fixed(kind, scale, &unhex(s(&r[2]))) {
            Err(_) => json!({"err": true}),
            Ok(Cell::Int(i)) => json!({"i": i.to_string()}),
            Ok(Cell::Big(t)) => json!({"i": t}),
            Ok(Cell::Date(t)) => json!({"d": t.format("%Y-%m-%d %H:%M:%S%.6f").to_string(), "s": enc(&Cell::Date(t).to_sqlite().unwrap())}),
            Ok(c) => enc(&c.to_sqlite().unwrap()),
        };
        d.same(|| format!("型 {kind} 位取り {scale} {}", r[2]), &r[3], &got);
    }
    for r in list(&g["texts"]) {
        d.same(|| format!("文字 {}", r[0]), &r[1], &json!(accdb::decode_text(&unhex(s(&r[0])))));
    }
    d.end("土6 ファイルを直接読む");
}

fn heard<T>(work: impl FnOnce() -> T) -> (T, J) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let keep = kept.clone();
    let out = log::with(Arc::new(move |name: &str, level: log::Level, text: &str| keep.lock().unwrap().push(json!([name, level.name(), text]))), work);
    let kept = kept.lock().unwrap().clone();
    (out, J::Array(kept))
}

fn shown(rows: &[TextRow]) -> J {
    json!(rows)
}

#[test]
fn 文を作る_失敗を分ける() {
    let g = golden("土6_アクセス.json");
    let mut d = Diff::default();
    for r in list(&g["lits"]) {
        d.same(|| format!("値 {r}"), &r[2], &json!(ab::sql_literal(s(&r[0]), s(&r[1]))));
    }
    for r in list(&g["scripts"]) {
        let a: Vec<&str> = list(&r[0]).iter().map(s).collect();
        d.same(|| format!("読む文 {}", r[0]), &r[1], &json!(ab::build_import_script(a[0], a[1], a[2], a[3])));
    }
    for r in list(&g["pushes"]) {
        let st: Vec<String> = list(&r[1]).iter().map(|t| s(t).into()).collect();
        d.same(|| format!("書く文 {}", r[1]), &r[2], &json!(ab::build_push_script(s(&r[0]), &st)));
    }
    for r in list(&g["kinds"]) {
        let e = ab::classify(r[0].as_i64(), s(&r[1]), "err");
        let (missing, failed) = (ab::missing_table(Some(&e)), Err(e.clone()));
        let got = json!([r[0], r[1], e.kind.name(), e.to_string(), missing, ab::failed_to_read(Path::new("表.accdb"), &failed), ab::failed_to_read(Path::new("x.DB"), &failed)]);
        d.same(|| format!("分け方 {} {}", r[0], r[1]), r, &got);
    }
    d.end("土6 文を作る・失敗を分ける");
}

#[test]
fn 動かしてやり直す() {
    let g = golden("土6_アクセス.json");
    let mut d = Diff::default();
    for r in list(&g["runs"]) {
        let (plan, used, waits) = (list(&r[0]), RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let execute = |script: &Path, limit: Duration| {
            let how = &plan[used.borrow().len()];
            let text = std::fs::read_to_string(script).unwrap().replace("\r\n", "\n");
            used.borrow_mut().push(json!([".vbs", script.file_name().unwrap().to_string_lossy().starts_with("nippou_") && script.extension().unwrap() == "vbs", text, limit.as_secs()]));
            match how.as_str() {
                Some("無い") => Err(NotRun::NotFound),
                Some(_) => Err(NotRun::TimedOut),
                None => Ok(Done { stdout: s(&how[0]).into(), stderr: s(&how[1]).into(), code: how[2].as_i64().unwrap() }),
            }
        };
        let sleep = |t: Duration| waits.borrow_mut().push(json!({"f": alltools_biz::pynum::repr(t.as_secs_f64())}));
        let runner = Runner { max_retry: r[1].as_u64().unwrap() as u32, execute: &execute, sleep: &sleep, ..Runner::default() };
        let (o, said) = heard(|| runner.run("台本\n2行目"));
        let got = json!([o.success, o.stdout, o.stderr, o.code, o.number, o.text, o.rows, o.attempts, o.error.map(|e| e.to_string())]);
        d.same(|| format!("動かす {}", r[0]), &json!([r[2], r[3], r[4], r[5]]), &json!([got, used.into_inner(), waits.into_inner(), said]));
    }
    d.end("土6 動かしてやり直す");
}

#[test]
fn 表を読む() {
    let g = golden("土6_アクセス.json");
    let (mut d, root) = (Diff::default(), Temp::new("アクセス"));
    let share = root.0.join("共有.sqlite3");
    make_db(&share, &g["share"]);
    let copier = Copier::new(&root.0.join("写し"));
    for r in list(&g["lites"]) {
        let (got, said) = heard(|| ab::import_table(&copier, &Runner::default(), &share, s(&r[0]), s(&r[1]), r[2].as_bool().unwrap()));
        let failed = ab::failed_to_read(&share, &got);
        let said: Vec<&J> = list(&said).iter().filter(|x| s(&x[0]).ends_with("importer")).collect();
        let (ok, rows, e) = match &got {
            Ok(rows) => (true, shown(rows), None),
            Err(e) => (false, json!([]), Some(e.to_string())),
        };
        d.same(|| format!("sqlite3 {} {}", r[0], r[1]), r, &json!([r[0], r[1], r[2], ok, rows, e, failed, said]));
    }
    for r in list(&g["csvs"]) {
        let write = |script: &Path, _: Duration| {
            let text = std::fs::read_to_string(script).unwrap();
            let out = text.split_once("SaveToFile \"").unwrap().1.split_once("\", 2").unwrap().0.to_string();
            std::fs::write(out, s(&r[0])).unwrap();
            Ok(Done { stdout: "OK:1".into(), ..Done::default() })
        };
        let runner = Runner { execute: &write, ..Runner::default() };
        let got = ab::import_table(&copier, &runner, &root.0.join("x.accdb"), "表", "", false).unwrap();
        d.same(|| format!("CSV {}", r[0]), &r[1], &shown(&got));
    }
    std::fs::write(root.0.join("開.accdb"), "x").unwrap();
    std::fs::write(root.0.join("開.laccdb"), "").unwrap();
    for r in list(&g["locks"]) {
        let c = ab::check_concurrent_access(&root.0.join(s(&r[0])));
        d.same(|| format!("開いている人 {}", r[0]), r, &json!([r[0], c.laccdb_present, c.exclusively_locked, c.others_may_be_editing(), c.message()]));
    }
    d.end("土6 表を読む");
}
