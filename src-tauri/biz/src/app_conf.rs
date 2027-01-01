//! ツールの `config/app.json`(元: 各ツールの `app_config.py`)。読めなければ既定の値で動く

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::{Map, Value as J};

use crate::pyjson::py_str;
use crate::pyjson_read::{decode, loads};

pub struct AppConf {
    path: PathBuf,
    data: J,
    pub load_error: String,
    disk: Mutex<(Option<SystemTime>, String)>,
}

/// 入れ子ごと、上の値で置き換える
fn merge(base: &Map<String, J>, over: &Map<String, J>) -> Map<String, J> {
    let mut out = base.clone();
    for (key, value) in over {
        let value = match (value, out.get(key)) {
            (J::Object(new), Some(J::Object(old))) => J::Object(merge(old, new)),
            _ => value.clone(),
        };
        out.insert(key.clone(), value);
    }
    out
}

fn read(path: &Path) -> Result<Map<String, J>, String> {
    let bytes = std::fs::read(path).map_err(|e| crate::pyos::open_text(&e, path))?;
    match loads(decode(&bytes)?)? {
        J::Object(o) => Ok(o),
        _ => Err("トップレベルがオブジェクトではありません".into()),
    }
}

/// 日報複合ツールの版(`<日報複合ツール>/config/app.json`)。読めなければ空
pub fn whole_version(bundle: &Path) -> String {
    let config = bundle.join("config");
    if !config.join("tools.json").is_file() {
        return String::new();
    }
    read(&config.join("app.json")).ok().and_then(|all| all.get("version").map(py_str)).unwrap_or_default()
}

impl AppConf {
    pub fn load(path: &Path, fallback: &J) -> Self {
        let base = fallback.as_object().cloned().unwrap_or_default();
        let (data, load_error) = match read(path) {
            Ok(raw) => (merge(&base, &raw), String::new()),
            Err(_) if !path.exists() => (base, format!("設定ファイルがありません: {}", path.display())),
            Err(why) => (base, format!("設定ファイルを読めませんでした ({}): {why}", path.display())),
        };
        Self { path: path.into(), data: J::Object(data), load_error, disk: Mutex::default() }
    }

    pub fn get(&self, key: &str) -> &J {
        key.split('.').fold(&self.data, |v, k| &v[k])
    }

    pub fn text(&self, key: &str) -> String {
        py_str(self.get(key))
    }

    /// `int(値)`
    pub fn int(&self, key: &str) -> i64 {
        let v = self.get(key);
        v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| crate::pynum::strip(v.as_str()?).parse().ok()).unwrap_or(0)
    }

    pub fn version(&self) -> String {
        self.text("version")
    }

    pub fn version_label(&self) -> String {
        format!("VER{}", self.version())
    }

    /// いまファイルに書いてある版(動いているあいだに入れ替えられたかを、画面が見る)
    pub fn version_on_disk(&self) -> String {
        let mut held = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(at) = std::fs::metadata(&self.path).and_then(|m| m.modified()) else { return self.version() };
        if held.0 != Some(at) {
            let Ok(raw) = read(&self.path) else { return self.version() };
            *held = (Some(at), raw.get("version").map_or_else(String::new, py_str));
        }
        if held.1.is_empty() { self.version() } else { held.1.clone() }
    }
}
