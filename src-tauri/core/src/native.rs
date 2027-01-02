//! exe の中で動かすツール(docs/Rust移行台帳.md)。大設定の「処理の切り替え」で Python に戻したツールは、ここでは作らない

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use alltools_biz::calendar::desk::Calendar;
use alltools_biz::inspection::desk::Inspection;
use alltools_biz::kanban::front::Kanban;
use alltools_biz::native::{Inside, Setup};
use alltools_biz::nippou::front::Nippou;
use alltools_biz::portal::Portal;
use alltools_biz::home;

use crate::bridge::{Bridge, Maker};
use crate::catalog::Tool;
use crate::instance::{self, Claim};
use crate::places;

/// 大設定のファイル
fn settings(root: &Path) -> (PathBuf, PathBuf) {
    let local = home::local_root("ALLTOOLS_LOCAL_DIR", &places::local_dir_name(root, "AllTools"));
    let own = std::env::var("ALLTOOLS_SETTINGS_PATH").ok().filter(|t| !t.trim().is_empty());
    let file = own.map_or_else(|| local.join("data").join("user_settings.json"), |t| t.trim().into());
    (local, file)
}

/// 大設定で Python に戻してあるか。読めなければ exe の処理で動く(理由は外枠の記録へ)
fn python_chosen(root: &Path, file: &Path, tool: &str) -> bool {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                places::shell_log(root, &format!("大設定の「処理の切り替え」を読めません(exe の処理で動きます): {e}"));
            }
            return false;
        }
    };
    serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')).ok()
        .and_then(|v| Some(v["python_tools"].as_array()?.iter().any(|t| t == tool))).unwrap_or(false)
}

fn claim(app_id: &str, local: &Path) -> Result<Box<dyn Any + Send + Sync>, bool> {
    match instance::claim(instance::DESKTOP, app_id, local) {
        Ok(Claim::Claimed(held)) => Ok(Box::new(held)),
        Ok(Claim::Running(kind)) => Err(kind == instance::BROWSER),
        // 錠を作れないだけなら、止めない(Python の側と同じ)
        Err(_) => Ok(Box::new(())),
    }
}

/// 切り替えたツールなら、exe の中で動かす作り方を渡す。`urls` は、ブラウザ版の各ツールの住所(入口が使う。窓では空)
pub fn install(bridge: &Arc<Bridge>, root: &Path, tool: &Tool, view: &str, demo: bool, urls: &str) {
    let urls = urls.to_string();
    let make: Box<dyn Fn(Setup) -> Arc<dyn Inside> + Send + Sync> = match tool.id.as_str() {
        "calendar" => Box::new(|s| Calendar::new(s)),
        "kanban" => Box::new(|s| Kanban::new(s)),
        "inspection" => Box::new(|s| Inspection::new(s)),
        "nippou" => Box::new(|s| Nippou::new(s)),
        "portal" => Box::new(move |s| Portal::new(s, urls.clone())),
        _ => return,
    };
    let (root, id, dir, view) = (root.to_path_buf(), tool.id.clone(), tool.dir.components().collect::<PathBuf>(), view.to_string());
    let maker: Maker = Box::new(move |tell, token| {
        let (alltools_local, alltools_settings) = settings(&root);
        if python_chosen(&root, &alltools_settings, &id) {
            return None;
        }
        let default_shared = places::config_text(&root, "shared_db_default");
        Some(make(Setup { dir: dir.clone(), bundle: root.clone(), token, view: view.clone(), demo, alltools_local, alltools_settings, default_shared, exe: std::env::current_exe().map_or_else(|_| String::new(), |p| p.display().to_string()),
                          claim: Arc::new(claim), tell }))
    });
    bridge.set_maker(maker);
}
