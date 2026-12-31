//! 点1 点検表: 名前の決め方・設定ファイル・読めなかったフォルダの残し方が Python と同じか。設定ファイルを読めないとき
#![allow(non_snake_case)]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use alltools_biz::inspection::list::Tell;
use alltools_biz::inspection::out::Out;
use alltools_biz::inspection::scan::{display_name, item_id, keep_unread, Inventory};
use alltools_biz::inspection::settings::{normalize_folder, Settings};
use alltools_biz::inspection::{conf, Ask, Boot, Business, Reply};
use common::*;
use serde_json::{json, Map, Value as J};

fn inventory(v: &J) -> Inventory {
    Inventory {
        unreadable: v["unreadable"].as_bool().unwrap(),
        kept: v["kept"].as_i64().unwrap(),
        notice: s(&v["notice"]).into(),
        ..Inventory::from_cache(v).unwrap()
    }
}

fn whole(i: &Inventory) -> J {
    let mut v = i.to_cache();
    v["unreadable"] = i.unreadable.into();
    v["kept"] = i.kept.into();
    v["notice"] = i.notice.as_str().into();
    v
}

#[test]
fn 名前と設定と残し方が全件同じ() {
    let g = golden("点1_一覧.json");
    let mut d = Diff::default();
    for n in list(&g["names"]) {
        let (cat, sub, base) = (s(&n[0]), s(&n[1]), s(&n[2]));
        d.same(|| format!("名前 {n}"), &n[4], &json!(display_name(cat, sub, base, n[3] == true)));
        d.same(|| format!("番号 {n}"), &n[5], &json!(item_id(cat, sub, base)));
    }
    for c in list(&g["confs"]) {
        let root = Temp::new("biz_conf");
        let path = root.0.join("c.json");
        if let Some(t) = c[0].as_str() {
            std::fs::write(&path, t).unwrap();
        }
        let got = conf::load(&path);
        d.same(|| format!("設定 {}", c[0]), &json!([c[1], c[2], c[3], c[4]]),
               &json!([got.root_folder, got.extensions, got.require_name_prefix, !got.load_error.is_empty()]));
        if !cfg!(windows) {
            d.same(|| format!("道 {}", c[1]), &c[5], &json!(normalize_folder(&got.root_folder)));
        }
    }
    // 道の区切りが違うので、Windows では見本と比べない(中身の決まりは同じ)
    for k in list(&g["keeps"]).iter().filter(|_| !cfg!(windows)) {
        let got = keep_unread(&inventory(&k[1]), Some(&inventory(&k[0])));
        d.same(|| format!("残す {} ← {}", k[1], k[0]), &k[2], &whole(&got));
        d.same(|| "画面の形".into(), &k[3], &got.to_dict());
    }
    d.end("点1 点検表の一覧");
}

struct Quiet;
impl Tell for Quiet {
    fn status(&self, _: J) {}
    fn inventory(&self, _: Option<J>) {}
}

/// (業務, 記録)
fn business(root: &Temp) -> (Business, Arc<Mutex<Vec<J>>>) {
    let said = Arc::new(Mutex::new(Vec::new()));
    let keep = said.clone();
    let boot = Boot { data_dir: root.0.join("data"), backup_dir: root.0.join("backup"), config: root.0.join("c.json"), ..Boot::default() };
    std::fs::write(root.0.join("c.json"), json!({"root_folder": root.0.join("表").to_string_lossy()}).to_string()).unwrap();
    (Business::new(boot, Out::new(move |r| keep.lock().unwrap().push(r)), Box::new(Quiet), |_| {}), said)
}

fn post(b: &Business, path: &str, body: J) -> Result<J, (u16, String)> {
    let body = body.as_object().cloned().unwrap_or_else(Map::new);
    match b.answer(&Ask { method: "POST", path, query: &[], screen: "", body }) {
        Ok(Reply::Json(_, v)) => Ok(v),
        Ok(other) => panic!("JSON ではありません: {other:?}"),
        Err(r) => Err((r.status, r.code)),
    }
}

/// 読めないのを「設定が無い」と取り違えて、上書きしたり既定のパスワードで通したりしない
#[test]
fn 設定を読めないあいだは書かない() {
    let root = Temp::new("biz_broken");
    std::fs::create_dir_all(root.0.join("data")).unwrap();
    let path = root.0.join("data/user_settings.json");
    std::fs::write(&path, "{\"admin_password\": ").unwrap();
    let (b, _) = business(&root);
    b.start().unwrap();
    let refused = Err((503, "SETTINGS_UNREADABLE".to_string()));
    assert_eq!(post(&b, "/api/settings", json!({"theme": "dark"})), refused);
    assert_eq!(post(&b, "/api/settings/admin-password", json!({"current": "", "new": "abcd", "confirm": "abcd"})), refused);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"admin_password\": ");
    // 直れば、そのまま保存できる(ほかの設定は残る)
    std::fs::write(&path, "{\"log_keep_days\": 90, \"dark_mode\": true}").unwrap();
    assert_eq!(post(&b, "/api/settings", json!({"theme": "light"})).unwrap()["settings_error"], "");
    assert_eq!(serde_json::from_str::<J>(&std::fs::read_to_string(&path).unwrap()).unwrap(), json!({"log_keep_days": 90, "theme_choice": "light"}));
}

#[test]
fn 写しは10個まで残す() {
    let root = Temp::new("biz_backup");
    let out = Arc::new(Out::new(|_| {}));
    let st = Settings::open(root.0.join("data"), root.0.join("backup"), "", "", out);
    for i in 0..15 {
        st.put("n", i.into()).unwrap();
    }
    let kept = tree(&root.0.join("backup"));
    assert_eq!(kept.len(), 10);
    assert!(s(kept.values().last().unwrap()).contains("13"), "いちばん新しい写しは、1つ前の中身");
}

/// 検索の途中でフォルダを変えたら、前のフォルダの一覧を出さない・控えない
#[test]
fn 検索の途中でフォルダを変える() {
    let root = Temp::new("biz_supersede");
    for (folder, files) in [("表", 400), ("別", 1)] {
        for i in 0..files {
            let dir = root.0.join(folder).join("甲").join(format!("乙{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("甲_乙{i}_x.xlsx")), "").unwrap();
        }
    }
    let (b, said) = business(&root);
    b.start().unwrap();
    for _ in 0..5 {
        post(&b, "/api/settings", json!({"root_folder": root.0.join("別").to_string_lossy()})).unwrap();
        post(&b, "/api/settings", json!({"reset_root_folder": true})).unwrap();
        post(&b, "/api/settings", json!({"root_folder": root.0.join("別").to_string_lossy()})).unwrap();
        assert!(b.list.inventory().is_none_or(|i| i.listed_files == 1));
    }
    b.list.wait(Duration::from_secs(20));
    assert_eq!(b.list.inventory().unwrap().listed_files, 1);
    let cache: J = serde_json::from_str(&std::fs::read_to_string(root.0.join("data/inventory_cache.json")).unwrap()).unwrap();
    assert_eq!(cache["listed_files"], 1);
    let done = said.lock().unwrap().iter().filter(|r| r["event"] == "scan").all(|r| r["fields"]["folder"] == b.settings.effective_root().as_str() || r["fields"]["found"] == 400);
    assert!(done);
    assert_eq!(b.list.status()["state"], "done");
}
