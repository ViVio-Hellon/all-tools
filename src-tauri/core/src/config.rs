//! この exe がどのフォルダの何か(起動のときに1度だけ決める)。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::catalog::Catalog;

struct Place {
    root: PathBuf,
    app_id: String,
    name: String,
    version: String,
    versions: String,
}

static PLACE: OnceLock<Place> = OnceLock::new();

/// ふだんの app_id。違うとき(試しの写し)は、ふだんの窓を前に出す仕組みを使わない
pub const APP_ID: &str = "nlm.all-tools";

pub fn init(root: &Path, catalog: Option<&Catalog>) {
    crate::places::set_log_root(root);
    let versions = catalog
        .map(|c| c.all().map(|t| format!("{}={}", t.id, version_of(&t.dir))).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let _ = PLACE.set(Place {
        root: root.to_path_buf(),
        app_id: catalog.map(|c| c.app_id.clone()).unwrap_or_else(|| APP_ID.into()),
        name: catalog.map(|c| c.name.clone()).unwrap_or_else(|| "日報複合ツール".into()),
        version: catalog.map(|c| c.version.clone()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into()),
        versions,
    });
}

fn version_of(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("config").join("app.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn app_id() -> String {
    PLACE.get().map(|p| p.app_id.clone()).unwrap_or_else(|| APP_ID.into())
}

pub fn display_name() -> String {
    PLACE.get().map(|p| p.name.clone()).unwrap_or_else(|| "日報複合ツール".into())
}

pub fn version() -> String {
    PLACE.get().map(|p| p.version.clone()).unwrap_or_else(|| env!("CARGO_PKG_VERSION").into())
}

/// 入口と全ツールの版。1つでも違えば「違う版」
pub fn version_set() -> String {
    PLACE.get().map(|p| p.versions.clone()).unwrap_or_default()
}

pub fn app_root() -> PathBuf {
    PLACE.get().map(|p| p.root.clone()).unwrap_or_else(crate::places::app_root)
}

pub fn local_root() -> PathBuf {
    crate::places::local_root(&app_root())
}

/// 状態と停止の受け渡しのファイルを置く所
pub fn runtime_dir() -> PathBuf {
    let dir = local_root().join("runtime");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// ふだんの置き場所と分けて動かしている(試しの写し・試験)
pub fn separate_place() -> bool {
    app_id() != APP_ID || std::env::var("ALLTOOLS_LOCAL_DIR").map(|v| !v.trim().is_empty()).unwrap_or(false)
}
