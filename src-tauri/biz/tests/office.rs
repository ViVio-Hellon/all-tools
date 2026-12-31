//! 点2 点検表のプレビューと印刷: 文・部数・設定の決まりと、Excel・Word の代わり(`fake_worker.py`)を相手に
//! 押した順の答え・記録・ログが Python と同じか
#![allow(non_snake_case)]
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alltools_biz::inspection::cache::{make_key, Cache};
use alltools_biz::inspection::conf;
use alltools_biz::inspection::office::{dummy_pdf, dummy_svg, pdf_range, Office};
use alltools_biz::inspection::out::{Out, Refusal};
use alltools_biz::inspection::preview::Preview;
use alltools_biz::inspection::printing::{parse_copies, Printing};
use alltools_biz::inspection::proc::Registry;
use alltools_biz::inspection::scan::{display_name, item_id, Category, Inventory, Item, Sub};
use alltools_biz::inspection::words::*;
use alltools_biz::inspection::worker::Machine;
use common::*;
use regex::Regex;
use serde_json::{json, Value as J};
use sha1::{Digest, Sha1};

fn kind(v: &str) -> Kind {
    if v == "word" { Kind::Word } else { Kind::Excel }
}

#[test]
fn 文と部数と設定が全件同じ() {
    let g = golden("点2_印刷.json");
    let mut d = Diff::default();
    for m in list(&g["messages"]) {
        let c = s(&m[0]);
        d.same(|| format!("文 {c}"), m, &json!([c, message_for(c, None), message_for(c, Some(Kind::Excel)), message_for(c, Some(Kind::Word))]));
    }
    for m in list(&g["stages"]) {
        d.same(|| "段".into(), m, &json!([m[0], stage_label(s(&m[0]))]));
    }
    for m in list(&g["errnos"]) {
        d.same(|| "番号".into(), m, &json!([m[0], explain_errno(s(&m[0]))]));
    }
    for m in list(&g["kinds"]) {
        d.same(|| "種類".into(), m, &json!([m[0], kind_of(s(&m[0])).key()]));
    }
    for m in list(&g["labels"]) {
        d.same(|| "呼び名".into(), m, &json!([m[0], app_label(list(&m[0]).iter().map(|k| kind(s(k))))]));
    }
    for m in list(&g["owners"]) {
        d.same(|| format!("開いている人 {}", m[0]), &m[1], &json!(owner_name_by(&unhex(s(&m[0])), |raw| cp932(raw).into_iter().collect()).unwrap_or_default()));
    }
    for m in list(&g["copies"]) {
        let raw = if m[0].is_object() { json!(float(&m[0])) } else { m[0].clone() };
        d.same(|| format!("部数 {m}"), &m[2], &parse_copies(&raw, m[1].as_u64().unwrap() as u32).map_or(json!({"err": true}), |n| json!(n)));
    }
    for m in list(&g["pdf_ranges"]) {
        d.same(|| "範囲".into(), m, &json!([m[0], m[1], pdf_range(m[0].as_i64().unwrap(), m[1].as_i64().unwrap())]));
    }
    d.same(|| "模擬".into(), &g["dummy"], &json!([dummy_svg("<点検&\"表'>"), hex(&dummy_pdf())]));
    for m in list(&g["keys"]).iter().filter(|_| !cfg!(windows)) {
        let key = make_key(s(&m[0]), m[1].as_u64().unwrap().into(), m[2].as_u64().unwrap(), s(&m[3]));
        d.same(|| "控えの名前".into(), &m[4], &json!(key));
    }
    let root = Temp::new("biz_office");
    for m in list(&g["confs"]) {
        let path = root.0.join("c.json");
        std::fs::write(&path, m[0].to_string()).unwrap();
        let c = conf::load(&path);
        let e = &c.office;
        d.same(|| format!("設定 {}", m[0]), &m[1],
               &json!([e.backend, e.disable_macros, e.block_password_prompt, e.preview_timeout_sec, e.print_item_timeout_sec,
                       e.exit_grace_sec, e.keep_alive_sec, e.scale, c.max_copies, e.close_open_copy]));
        // 見本は、設定に書いたままの名前で作ってある(動かすときの名前は backend で決まる)
        let tail = |v: &str| v.split_once('|').unwrap().1.to_string();
        let office = Arc::new(Office::new(None, || ()));
        let p = Preview::new(e.clone(), office, Cache::new(root.0.join("cache")), Arc::new(Out::new(|_| ())));
        let got: Vec<String> = [(Kind::Excel, true), (Kind::Excel, false), (Kind::Word, true), (Kind::Word, false)]
            .into_iter().map(|(k, pdf)| tail(&p.variant(k, pdf))).collect();
        let want: Vec<String> = list(&m[2]).iter().map(|v| tail(s(v))).collect();
        d.same(|| format!("控えの作り方 {}", m[0]), &json!(want), &json!(got));
    }
    d.end("点2 の決まり");
}

/// 実行のたびに変わるものを消す(`rust_golden.py` の `steady` と同じ決まり)
struct Steady([(Regex, &'static str); 4]);

impl Steady {
    fn new() -> Self {
        let r = |t: &str| Regex::new(t).unwrap();
        Self([(r(r"\b[0-9a-f]{32}\b"), "<鍵>"), (r(r"\b(job|pid)=[0-9a-f]+"), "$1=0"), (r(r"\b\d+ ?ms"), "0ms"), (r(r"\b\d+\.\d秒"), "0秒")])
    }

    fn of(&self, v: &J) -> J {
        const CHANGING: [&str; 7] = ["started_at", "finished_at", "generated_at", "elapsed_ms", "job", "job_id", "ref"];
        match v {
            J::String(t) => json!(self.0.iter().fold(t.clone(), |t, (r, to)| r.replace_all(&t, *to).into_owned())),
            J::Array(a) => a.iter().map(|x| self.of(x)).collect(),
            J::Object(o) => J::Object(o.iter().map(|(k, x)| {
                let empty = x.is_null() || x == "" || x.as_f64() == Some(0.0);
                (k.clone(), if CHANGING.contains(&k.as_str()) && !empty { json!(0) } else { self.of(x) })
            }).collect()),
            other => other.clone(),
        }
    }
}

const TREE: [&str; 5] = ["梱包_日常_1号機.xlsx", "梱包_日常_fail.xls", "梱包_日常_手順.docx", "梱包_日常_一覧.doc", "梱包_日常_エラー.xlsm"];

fn no_blank(o: &J) -> J {
    J::Object(o.as_object().unwrap().iter().filter(|(k, v)| *k != "screen" && !v.is_null() && *v != "").map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn answer(r: Result<J, Refusal>) -> J {
    match r {
        Ok(v) => json!(["ok", v]),
        Err(e) => json!(["断り", e.status, e.code, e.message, e.detail.unwrap_or_default(), e.context.map_or(json!({}), |c| no_blank(&J::Object(*c)))]),
    }
}

/// `~$` の中身(先頭の長さ・ANSI の名前・54バイト目からの長さと UTF-16 の名前)
fn owner_file(name: &str) -> Vec<u8> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    let mut out = vec![wide.len() as u8];
    out.extend(encoding_rs::SHIFT_JIS.encode(name).0.iter());
    out.resize(54, b' ');
    out.extend([wide.len() as u8, 0]);
    out.extend(wide.iter().flat_map(|c| c.to_le_bytes()));
    out
}

fn python() -> String {
    std::env::var("ALLTOOLS_PYTHON").unwrap_or_else(|_| if cfg!(windows) { "python" } else { "python3" }.into())
}

/// 1つの場面を、見本と同じ順で動かす。答え・記録・ログ・残った控えの数
fn scene(extra: &J, conf_: &J, steps: &[J]) -> J {
    let root = Temp::new("biz_scene");
    let folder = root.0.join("表").join("梱包").join("日常");
    std::fs::create_dir_all(&folder).unwrap();
    let items: Vec<Item> = TREE.iter().map(|name| {
        let path = folder.join(name);
        std::fs::write(&path, b"x").unwrap();
        let (stem, ext) = name.rsplit_once('.').unwrap();
        Item { id: item_id("梱包", "日常", name), name: display_name("梱包", "日常", stem, true).unwrap(), file_name: (*name).into(),
               category: "梱包".into(), subcategory: "日常".into(), path: path.display().to_string(), ext: ext.into(), size: 1, modified: 1.0 }
    }).collect();
    let inventory = Inventory { root: "x".into(), root_exists: true, scanned_at: 1.0,
        categories: vec![Category { name: "梱包".into(), subs: vec![Sub { name: "日常".into(), items: items.clone(), unmatched: vec![] }] }], ..Default::default() };

    let heard: Arc<Mutex<Vec<J>>> = Arc::default();
    let keep = heard.clone();
    let out = Arc::new(Out::new(move |v| keep.lock().unwrap().push(v)));
    let mut settings = json!({"backend": "vbscript", "preview_timeout_sec": 5, "print_item_timeout_sec": 5, "excel_exit_grace_sec": 1});
    settings.as_object_mut().unwrap().extend(conf_.as_object().unwrap().clone());
    let place = root.0.join("c.json");
    std::fs::write(&place, json!({"excel": settings}).to_string()).unwrap();
    // 設定ファイルの読み方では、待つ秒数に下の限りがある。見本は、限りより短い値をじかに渡している
    let mut c = conf::load(&place).office;
    let n = |k: &str| settings[k].as_u64().unwrap();
    (c.preview_timeout_sec, c.print_item_timeout_sec, c.exit_grace_sec) = (n("preview_timeout_sec"), n("print_item_timeout_sec"), n("excel_exit_grace_sec"));

    let run = "import os,runpy,sys; os.environ['ISP_FAKE_TEMP']=sys.argv[1]; sys.argv=sys.argv[2:]; runpy.run_path(sys.argv[0], run_name='__main__')";
    let fake = repo().join("tools/inspection/tests/fake_worker.py");
    let command = vec![python(), "-c".into(), run.into(), root.0.join("temp").display().to_string(), fake.display().to_string(), "session".into(), extra.to_string()];
    let registry = Arc::new(Registry::new(root.0.join("runtime").join("tracked_processes.json"), out.clone()));
    let machine = Machine::new(c.clone(), command, fake, registry.clone(), out.clone(), || "P1".into());
    let office = Arc::new(Office::new(Some(machine), || ()));
    let preview = Preview::new(c, office.clone(), Cache::new(root.0.join("cache")), out.clone());
    let printing = Printing::new(100, office.clone(), || "P1".into(), out.clone(), || ());

    let mut results: Vec<J> = vec![];
    for step in steps {
        let what = s(&step[0]);
        let targets = &list(step)[1..];
        let item = |v: &J| v.as_u64().map(|i| &items[i as usize]);
        match what {
            "preview" | "force" | "image" => {
                let mut got = answer(preview.get(item(&targets[0]), what == "force", "", what == "image"));
                if got[0] == "ok" {
                    let key = s(&got[1]["key"]).to_string();
                    let (data, mime) = preview.image(&key).unwrap();
                    got.as_array_mut().unwrap().push(json!([hex(&Sha1::digest(&data)), mime]));
                }
                results.push(got);
            }
            "print" | "copies" | "stop" => {
                let (copies, of) = if what == "copies" { (targets[0].clone(), &targets[1..]) } else { (json!(2), targets) };
                let ids: Vec<J> = of.iter().map(|v| json!(item(v).map_or("無い", |i| i.id.as_str()))).collect();
                let mut got = answer(printing.start(&ids, &copies, Some(&inventory), "s1"));
                if got[0] == "ok" {
                    if what == "stop" {
                        let _ = printing.cancel();
                    }
                    assert!(printing.wait_idle(Duration::from_secs(60)));
                    got = json!(["ok", printing.status()]);
                }
                results.push(got);
            }
            "cancel" => results.push(answer(printing.cancel())),
            "owner" => {
                let i = targets[0].as_u64().unwrap() as usize;
                let name = if i == 2 { TREE[i].chars().skip(2).collect() } else { TREE[i].to_string() };
                std::fs::write(folder.join(format!("~${name}")), owner_file("現場 太郎")).unwrap();
            }
            "delete" => std::fs::remove_file(&item(&targets[0]).unwrap().path).unwrap(),
            _ => panic!("知らない操作 {what}"),
        }
    }
    office.shutdown("試験", Duration::from_secs(30));
    let left = registry.entries().len();
    let heard = heard.lock().unwrap().clone();
    let said: Vec<J> = heard.iter().filter(|v| v.get("event").is_some()).map(|v| json!([v["event"], v["result"], no_blank(&v["fields"])])).collect();
    let mut logs: Vec<J> = heard.iter().filter(|v| v.get("log").is_some()).map(|v| json!([v["log"], v["level"], v["text"]])).collect();
    // 起こしたときの1行は、Rust では `Business::start` が書く
    logs.insert(0, json!(["app.excel", "INFO", "Excel連携方式: vbscript"]));
    if steps.iter().any(|x| x[0] == "stop") {
        logs.sort_by_key(|v| (s(&v[0]).to_string(), s(&v[1]).to_string(), s(&v[2]).to_string()));
    }
    no_place(&json!([results, said, logs, left]), Path::new(&root.0))
}

/// Windows では、絵を本物のクリップボードから読む(見本と違う)ので、印刷だけの場面の答えを比べる
#[test]
fn 押した順の答えと記録とログが同じ() {
    let g = golden("点2_印刷.json");
    let runs: Vec<J> = list(&g["runs"]).iter()
        .filter(|r| !cfg!(windows) || list(&r[3]).iter().all(|x| ["print", "copies", "stop", "cancel"].contains(&s(&x[0])))).cloned().collect();
    let steady = Steady::new();
    let d = Mutex::new(Diff::default());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|t| {
        for _ in 0..4 {
            t.spawn(|| {
                while let Some(r) = runs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let got = steady.of(&scene(&r[1], &r[2], list(&r[3])));
                    let mut d = d.lock().unwrap();
                    for (i, part) in ["答え", "記録", "ログ", "残り"].iter().enumerate().take(if cfg!(windows) { 1 } else { 4 }) {
                        d.same(|| format!("{} の {part}", r[0]), &r[4][i], &got[i]);
                    }
                }
            });
        }
    });
    d.into_inner().unwrap().end("点2 の場面");
}
