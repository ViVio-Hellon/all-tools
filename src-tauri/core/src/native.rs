//! 各ツールの作り方(docs/Rust移行台帳.md)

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

fn claim(app_id: &str, local: &Path) -> Result<Box<dyn Any + Send + Sync>, bool> {
    match instance::claim(instance::DESKTOP, app_id, local) {
        Ok(Claim::Claimed(held)) => Ok(Box::new(held)),
        Ok(Claim::Running(kind)) => Err(kind == instance::BROWSER),
        // 錠を作れないだけなら、止めない
        Err(_) => Ok(Box::new(())),
    }
}

/// そのツールの作り方を渡す。`urls` は、ブラウザ版の各ツールの住所(入口が使う。窓では空)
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
    let (root, dir, view) = (root.to_path_buf(), tool.dir.components().collect::<PathBuf>(), view.to_string());
    let maker: Maker = Box::new(move |tell, token| {
        let (alltools_local, alltools_settings) = settings(&root);
        let default_shared = places::config_text(&root, "shared_db_default");
        make(Setup { dir: dir.clone(), bundle: root.clone(), token, view: view.clone(), demo, alltools_local, alltools_settings, default_shared, exe: std::env::current_exe().map_or_else(|_| String::new(), |p| p.display().to_string()),
                          claim: Arc::new(claim), tell })
    });
    bridge.set_maker(maker);
}
