//! 土7 画面の覚え・フォルダーへ直接書く: Python の答えと全件同じか・同時に書くとき
#![allow(non_snake_case)]
mod common;

use alltools_biz::save_out::{self as so, SaveOut};
use alltools_biz::ui_memory::{self as ui, ApplyError, Memory};
use common::*;
use serde_json::{json, Map, Value as J};

fn refused(e: ApplyError) -> J {
    match e {
        ApplyError::Refused(t) => json!({"err": t}),
        ApplyError::Io(e) => json!({"err": e.to_string()}),
    }
}

#[test]
fn 画面の覚えが全件同じ() {
    let g = golden("土7_画面.json");
    let words = |k: &str| list(&g[k]).iter().map(s).collect::<Vec<_>>();
    let mut d = Diff::default();
    for m in list(&g["memories"]) {
        let root = Temp::new("biz_ui");
        if let Some(t) = m[0].as_str() {
            std::fs::write(root.0.join(ui::FILENAME), t).unwrap();
        }
        let memory = Memory::new(&root.0, &words("names"), &words("prefixes"), "色");
        let got: Vec<J> = list(&m[1]).iter().map(|b| memory.apply(b).map_or_else(refused, J::Object)).collect();
        d.same(|| format!("覚え {} {}", m[0], m[1]), &m[2], &json!(got));
        if !m[4].is_null() {
            d.same(|| "画面の頭".into(), &m[4], &json!(memory.tag("印", "")));
        }
        let files: Map<String, J> = tree(&root.0).into_iter().map(|(k, v)| (if k.contains("壊れていた") { "脇へ".into() } else { k }, v)).collect();
        d.same(|| format!("書いた中身 {} {}", m[0], m[1]), &m[3], &J::Object(files));
    }
    let root = Temp::new("biz_ui_size");
    let memory = Memory::new(&root.0, &words("names"), &[], "");
    for z in list(&g["sizes"]) {
        let text = "長".repeat(z[0].as_u64().unwrap() as usize);
        let got = memory.apply(&json!({"set": {"色": text}})).map_or_else(refused, |v| json!(s(&v["色"]).chars().count()));
        d.same(|| format!("大きさ {}", z[0]), &z[1], &got);
    }
    for t in list(&g["theme"]) {
        let path = root.0.join("u.json");
        let _ = std::fs::remove_file(&path);
        if let Some(t) = t[0].as_str() {
            std::fs::write(&path, t).unwrap();
        }
        d.same(|| format!("色 {}", t[0]), &t[1], &json!(ui::shell_theme(&path)));
    }
    d.end("土7 画面の覚え");
}

#[test]
fn 同時に書いても覚えが欠けない() {
    let root = Temp::new("biz_ui_many");
    let memory = Memory::new(&root.0, &[], &["書きかけ:"], "");
    std::thread::scope(|scope| {
        for i in 0..8 {
            let memory = &memory;
            scope.spawn(move || for n in 0..10 {
                memory.apply(&json!({"set": {format!("書きかけ:{i}-{n}"): "x"}})).unwrap();
            });
        }
    });
    assert_eq!(memory.values().len(), 80);
}

#[test]
fn フォルダーへの書き出しが全件同じ() {
    let g = golden("土7_画面.json");
    let mut d = Diff::default();
    let show = |e: so::Refused, root: &std::path::Path| json!({"err": [e.code, no_place(&json!(e.message), root), e.status]});
    for c in list(&g["clean"]) {
        d.same(|| format!("名前 {}", c[0]), &c[1], &so::clean_name(s(&c[0])).map_or_else(|e| json!({"err": e.message}), |t| json!(t)));
    }
    for x in list(&g["saves"]) {
        let (root, out) = (Temp::new("biz_out"), SaveOut::default());
        plant(&root.0, x[0].as_object().unwrap());
        for a in list(&x[1]) {
            let ask = &a[0];
            let folder = if s(&ask[0]).is_empty() { root.0.clone() } else { root.0.join(s(&ask[0])) };
            let got = out.save(&folder, s(&ask[1]), s(&ask[2]).into(), ask[3].as_bool().unwrap());
            assert!(got.is_err() || out.may_open(&folder).is_ok(), "書いたフォルダーは開ける");
            let got = got.map_or_else(|e| show(e, &root.0), |p| no_place(&json!(p.display().to_string()), &root.0));
            d.same(|| format!("書く {x}"), &a[1], &got);
        }
        d.same(|| format!("書いたあと {x}"), &x[2], &json!(tree(&root.0)));
    }
    for x in list(&g["folders"]) {
        let root = Temp::new("biz_pick");
        for file in list(&x[0]) {
            plant(&root.0, json!({s(file): "x"}).as_object().unwrap());
        }
        let path = if s(&x[1]).is_empty() { root.0.clone() } else { root.0.join(s(&x[1])) };
        let r = so::folders(&path.display().to_string());
        let above = root.0.parent().unwrap().display().to_string();
        let parent = if r.parent == above { "<場所>".into() } else { r.parent };
        let got = no_place(&json!([r.path, parent, r.dirs, r.message]), &root.0);
        d.same(|| format!("選ぶ {}", x[0]), &x[2], &got);
    }
    let none = SaveOut::default();
    assert_eq!(none.may_open(std::path::Path::new("/")).unwrap_err().code, "not_written");
    assert_eq!(none.save(std::path::Path::new("相対"), "a.csv", vec![], false).unwrap_err().code, "no_folder");
    assert_eq!(so::folders(" ").path, s(&g["empty"]));
    let slow = so::reason(std::path::Path::new("x"), &std::io::Error::from(std::io::ErrorKind::TimedOut));
    assert_eq!(slow, "フォルダーから返事がありません(共有フォルダーに届いていないようです): x");
    d.end("土7 フォルダーへの書き出し");
}
