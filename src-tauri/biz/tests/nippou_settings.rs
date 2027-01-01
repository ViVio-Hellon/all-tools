//! 日8 設定・管理者の画面まわり: Python の答えと全件同じか
#![recursion_limit = "256"]
mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use alltools_biz::nippou::conf::{self, Conf, AUTO_MINUTES, WARN_MINUTES};
use alltools_biz::nippou::sounds;
use common::*;
use serde_json::{json, Value as J};

#[test]
fn 置き場所と音のファイルが全件同じ() {
    let (g, mut d) = (golden("日8_置き場所.json"), Diff::default());
    for (n, x) in list(&g["場面"]).iter().enumerate() {
        let root = Temp::new("biz_places");
        let real = |t: &str| t.replace("<場所>", &root.0.display().to_string());
        let deep = |v: &J| -> J { v.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.clone(), |t| json!(real(t))))).collect::<serde_json::Map<_, _>>().into() };
        plant(&root.0, x["files"].as_object().unwrap());
        let env: BTreeMap<String, String> = x["環境"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), real(s(v)))).collect();
        let settings = |v: &J| deep(v).to_string();
        let dist = json!({"format": 1, "settings": deep(&x["配布"])}).to_string();
        std::fs::create_dir_all(root.0.join("アプリ/配布設定")).unwrap();
        std::fs::write(root.0.join("アプリ/配布設定/設定.json"), dist).unwrap();
        let app_dir = env.get("NIPPOU_APP_DIR").map(PathBuf::from);
        let file = app_dir.unwrap_or_else(|| root.0.join("手元/runtime"));
        std::fs::create_dir_all(&file).unwrap();
        std::fs::write(file.join("user_config.json"), settings(&x["端末"])).unwrap();
        let c = Conf::new(&root.0.join("アプリ"), &root.0.join("手元"), &root.0.join("家"), Arc::new(move |k| env.get(k).cloned()));
        let one = |p: PathBuf| json!(p.display().to_string());
        let maybe = |p: Option<PathBuf>| p.map_or(J::Null, one);
        let many = |p: Vec<PathBuf>| p.into_iter().map(one).collect::<J>();
        let (files, problem) = conf::sound_files(&c);
        let relative: Vec<J> = list(&x["got"]["相対"]).iter().map(|t| json!([t[0], c.is_relative(s(&t[0]))])).collect();
        let heard: Vec<J> = list(&x["got"]["聞いてみる"]).iter().map(|t| json!([t[0], conf::sound_named(&c, s(&t[0])).map_or_else(String::new, |p| p.display().to_string())])).collect();
        let got = json!({
            "access_dir": one(c.access_dir()), "gw_reference_dir": one(c.reference_dir()), "monthly_dir": one(c.monthly_dir()), "sound_dir": one(c.sound_dir()), "wip_master_dir": one(c.wip_dir()),
            "wip_master_dir_2": maybe(c.wip_dir2()), "coil_master_dir": one(c.coil_dir()), "coil_master_filename": c.coil_name(), "material_master_dir": one(c.material_dir()),
            "transmission_master_path": one(c.transmission()), "access_db_name": c.access_db_name(), "access_db_path": one(c.access_db()), "standard_time_db_path": one(c.standard_db()),
            "sqlite_path": one(c.sqlite_path()), "gw_lot_master_path": one(c.lot_paths().remove(0)), "gw_order_master_path": one(c.order_paths().remove(0)), "gw_hiki_master_path": one(c.hiki_paths().remove(0)),
            "gw_lot_master_paths": many(c.lot_paths()), "gw_order_master_paths": many(c.order_paths()), "gw_hiki_master_paths": many(c.hiki_paths()), "gw_material_master_path": one(c.material()),
            "vc_master_path": one(c.vc_master()), "gw_coil_master_paths": many(c.coil_paths()), "gw_coil_master_path": one(c.coil_path()), "line_target_path": one(c.line_target()),
            "stop_reason_csv_path": one(c.stop_reason_csv()), "log_dir": one(c.log_dir()), "default_log_dir": one(c.default_log_dir()), "report_output_dir": one(c.report_dir()),
            "report_output_dir_2": maybe(c.report_dir2()), "standard_time_output_dir": one(c.standard_out_dir()), "local_backup_root": one(c.backup_root()), "flash_report_dir": maybe(c.flash_dir()),
            "summary_csv_dirs": many(c.summary_dirs()), "候補": many(c.vc_candidates()), "相対": relative,
            "音": sounds::SOUNDS.iter().map(|s| json!([s.key, c.sound_file(s.key), c.sound_path(s.key).map_or_else(String::new, |p| p.display().to_string())])).collect::<J>(),
            "音の一覧": [json!(files), json!(!problem.is_empty())], "鳴らせる": conf::playable(&c), "聞いてみる": heard,
            "言葉": sounds::SOUNDS.iter().map(|s| json!(s.texts(WARN_MINUTES, AUTO_MINUTES))).collect::<J>(),
        });
        let got = no_place(&got, &root.0);
        for (k, want) in x["got"].as_object().unwrap() {
            d.same(|| format!("場面{n} {k} {} {} {}", x["端末"], x["配布"], x["環境"]), &no_place(want, &root.0), &got[k]);
        }
    }
    d.end("日8 置き場所");
}
