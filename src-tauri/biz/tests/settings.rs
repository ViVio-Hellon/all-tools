//! 土5 設定・配布設定・管理者パスワード・アクセス権限: Python の答えと全件同じか・読めないとき
#![allow(non_snake_case)]
mod common;

use std::path::Path;

use alltools_biz::access_rights::{self as ar, Identity};
use alltools_biz::admin_password as ap;
use alltools_biz::distribution::{self as dist, Places};
use alltools_biz::line_names as ln;
use alltools_biz::sqlite_toolkit::Row;
use alltools_biz::user_settings::{self as us, Origin, Settings};
use common::*;
use serde_json::{json, Map, Value as J};

fn obj(v: &J) -> &Map<String, J> {
    v.as_object().unwrap()
}

#[test]
fn 端末の設定の読み書きが全件同じ() {
    let g = golden("土5_設定.json");
    let mut d = Diff::default();
    for x in list(&g["stored"]) {
        let root = Temp::new("biz_set");
        if let Some(t) = x[0].as_str() {
            plant(&root.0, obj(&json!({"data/user_settings.json": t})));
        }
        let set = Settings::new(&root.0.join("data").join("user_settings.json"));
        for op in list(&x[1]) {
            if s(&op[0]) == "forget" { set.forget(s(&op[1])) } else { set.save_many(obj(&op[1]).clone()) }.unwrap();
        }
        d.same(|| format!("書いた中身 {} {}", x[0], x[1]), &x[2], &json!(tree(&root.0)));
        let (data, shared) = (set.load_checked().unwrap(), obj(&x[3]));
        for k in list(&x[4]) {
            let key = s(&k[0]);
            let (mine, site) = (data.get(key), shared.get(key));
            let origin = match us::origin(mine, site) { Origin::None => "", Origin::Terminal => "terminal", Origin::Site => "site" };
            let got = json!([key, us::get(key, &data, site), us::terminal_value(key, &data).or(if us::is_set(mine) { mine } else { None }), origin]);
            d.same(|| format!("値 {key} {data:?} {shared:?}"), k, &got);
        }
    }
    d.end("土5 端末の設定");
}

/// 読めないときに書くと、ほかの設定が全部消える。だから書かない
#[test]
fn 設定を読めないときは書かない() {
    let root = Temp::new("biz_noread");
    let path = root.0.join("u.json");
    std::fs::create_dir(&path).unwrap();
    let why = Settings::new(&path).save("a", json!(1)).unwrap_err();
    assert!(why.contains("を読めませんでした") && why.ends_with("書きませんでした"), "{why}");
    assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 1);
}

#[test]
fn 同時に書いても設定が欠けない() {
    let root = Temp::new("biz_many");
    let set = Settings::new(&root.0.join("u.json"));
    std::thread::scope(|scope| {
        for i in 0..8 {
            let set = &set;
            scope.spawn(move || (0..10).for_each(|n| set.save(&format!("{i}-{n}"), json!(n)).unwrap()));
        }
    });
    assert_eq!(set.load_checked().unwrap().len(), 80);
    assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 1, "途中のファイルが残らない");
}

#[test]
fn 管理者パスワードの照合が全件同じ() {
    let g = golden("土5_設定.json");
    let default = s(&g["default"]);
    let mut d = Diff::default();
    for e in list(&g["encoded"]) {
        d.same(|| "撹拌".into(), &e[3], &json!(ap::encode(s(&e[0]), &unhex(s(&e[1])), e[2].as_u64().unwrap() as u32)));
    }
    for m in list(&g["matches"]) {
        d.same(|| format!("合うか {m}"), &m[2], &json!(ap::matches(s(&m[0]), s(&m[1]))));
    }
    for (n, c) in list(&g["changes"]).iter().enumerate() {
        let root = Temp::new("biz_pass");
        if !c[0].is_null() {
            std::fs::write(root.0.join("u.json"), json!({"admin_password": c[0], "残る": 1}).to_string()).unwrap();
        }
        let (set, a) = (Settings::new(&root.0.join("u.json")), |i: usize| s(&c[3][i]));
        let r = if s(&c[2]) == "change" {
            ap::change(&set, c[1].as_str(), default, a(0), a(1), a(2), b"saltsaltsaltsalt")
        } else {
            ap::reset(&set, c[1].as_str(), default, a(0))
        };
        let got = match r {
            Ok(t) => json!([true, t, ""]),
            Err(e) => json!([false, e.message, e.reason]),
        };
        let files = tree(&root.0);
        let same = |v: &J| -> Vec<J> { obj(v).values().map(|t| serde_json::from_str(s(t)).unwrap()).collect() };
        d.same(|| format!("変える {n}"), &c[4], &got);
        d.same(|| format!("変えたあと {n}"), &json!(same(&c[5])), &json!(same(&json!(files))));
    }
    d.end("土5 管理者パスワード");
}

#[test]
fn ラインの名前とアクセス権限が全件同じ() {
    let g = golden("土5_設定.json");
    let mut d = Diff::default();
    for l in list(&g["lines"]) {
        let (w, r) = (s(&l[0]), ln::read(s(&l[0])));
        let got = json!([w, ln::same(w), ln::upgrade(w), ln::upgrade_key(w), ln::label(w, "3"), [r.code, &r.number, &r.problem], ln::hint(w), ln::check(w)]);
        d.same(|| format!("ライン {w:?}"), l, &got);
    }
    for t in list(&g["tokens"]) {
        d.same(|| format!("語 {t}"), &t[1], &json!(ar::tokens(s(&t[0]))));
    }
    for x in list(&g["decided"]) {
        let table: Vec<Row> = list(&x[0]).iter().map(|r| Row(list(r).iter().map(|c| (s(&c[0]).into(), value(&c[1]))).collect())).collect();
        for w in list(&x[1]) {
            let me = Identity { login: s(&w[0][0]).into(), pc: s(&w[0][1]).into(), office: s(&w[0][2]).into() };
            let r = ar::decide(&table, &me);
            let hits: Vec<J> = r.rows.iter().map(|h| json!([h.number, h.matched_by, h.matched_value, h.rights])).collect();
            let got = json!([r.admin, r.full_access, r.line, r.number, r.lines, hits, r.ignored, r.problem, r.applied_key(), r.summary()]);
            d.same(|| format!("権限 {} {}", x[0], w[0]), &w[1], &got);
        }
        let found: Vec<J> = ar::inspect(&table).iter().map(|f| json!([f.number, f.key, f.message, f.describe()])).collect();
        d.same(|| format!("直すところ {}", x[0]), &x[2], &json!(found));
    }
    d.end("土5 ラインの名前とアクセス権限");
}

fn places(root: &Path) -> Places {
    Places { launch_dir: root.join("tools").join("nippou"), dist_dir: None, integrated_dir: None, terminal_sound_dir: root.join("手元").join("音声") }
}

/// 設定ファイルの中の道は `\` が2つ重なる(Windows)。両方の書き方を消す
fn plain(v: &J, root: &Path) -> J {
    let twice = root.display().to_string().replace('\\', "\\\\");
    let text = serde_json::to_string(v).unwrap().replace(&twice.replace('\\', "\\\\"), "<場所>");
    let text = no_place(&serde_json::from_str(&text).unwrap(), root).to_string();
    serde_json::from_str(&text.replace("<場所>//手元//音声", "<場所>/手元/音声")).unwrap()
}

#[test]
fn 道の消し方はWindowsの書き方でも同じ() {
    let root = Path::new(r"C:\Temp\a");
    let path = r"C:\Temp\a\手元\音声";
    let file = serde_json::to_string_pretty(&json!({"sound_dir": path, "ほか": r"X:\共有"})).unwrap();
    assert_eq!(plain(&json!([path, file]), root),
               json!(["<場所>/手元/音声", "{\n  \"sound_dir\": \"<場所>/手元/音声\",\n  \"ほか\": \"X://共有\"\n}"]));
}

#[test]
fn 配布設定の読み方と当て方が全件同じ() {
    let g = golden("土5_設定.json");
    let mut d = Diff::default();
    for t in list(&g["stamps"]) {
        d.same(|| format!("作った日時 {}", t[0]), &t[1], &json!(dist::stamp(s(&t[0]))));
    }
    for (n, x) in list(&g["shares"]).iter().enumerate() {
        let root = Temp::new("biz_dist");
        std::fs::create_dir_all(root.0.join("tools").join("nippou")).unwrap();
        plant(&root.0, obj(&x[0]));
        let (at, set) = (places(&root.0), Settings::new(&root.0.join("手元").join("u.json")));
        let hand = || json!(if root.0.join("手元").is_dir() { tree(&root.0.join("手元")) } else { Default::default() });
        let mut got = json!({"error": false});
        match dist::read(&at) {
            Err(_) => got["error"] = json!(true),
            Ok(None) => {}
            Ok(Some(b)) => {
                let (applied, kept) = dist::reading(&at, &b, &set.load_checked().unwrap());
                let sounds: Vec<_> = b.sounds.iter().map(|p| p.file_name().unwrap().to_string_lossy()).collect();
                let values: Vec<J> = ["sound_dir", "report_out_dir", "terminal_line"].iter().map(|k| json!([k, dist::value(&at, k)])).collect();
                got = json!({"error": false, "settings": b.settings, "sounds": sounds, "at": b.created_at, "on": b.created_on, "legacy": b.legacy,
                             "integrated": b.integrated, "file": b.file.as_ref().map_or(String::new(), |p| p.display().to_string()),
                             "source": b.source.display().to_string(), "contents": dist::contents(&b), "reading": [applied, kept], "values": values});
                let r = dist::apply(&at, &b, &set, x[1].as_bool().unwrap(), "2026-12-03 04:05");
                (got["text"], got["after"]) = (json!(r.as_text()), hand());
                (got["applied"], got["kept"]) = (json!(r.applied), json!(r.kept));
                let r = dist::apply(&at, &b, &set, false, "2026-12-03 04:05");
                got["again"] = json!([r.applied, r.kept, hand()]);
            }
        }
        let (want, got) = (obj(&x[2]), plain(&got, &root.0));
        assert_eq!(want.len(), obj(&got).len(), "{n}: {want:?}\n{got}");
        for (key, w) in want {
            d.same(|| format!("配布設定 {n} {key} {}", x[0]), w, &got[key]);
        }
    }
    d.end("土5 配布設定");
}
