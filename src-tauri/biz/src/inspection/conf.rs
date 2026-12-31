//! `config/inspection.json`(業務の設定)。元: `settings_service.py` の `load_inspection_config`。
//! ここで使うのは一覧の分だけ(Excel・印刷の分は 点2 で足す)

use std::path::Path;

use serde_json::Value as J;

use crate::pyjson::py_str;
use crate::pynum::strip;

pub const DEFAULT_EXTENSIONS: [&str; 6] = ["xlsm", "xlsx", "xls", "doc", "docx", "docm"];
/// 前の版の既定。設定ファイルがこれのままなら Word も足して読む
const OLD_EXTENSIONS: [&str; 3] = ["xls", "xlsm", "xlsx"];

#[derive(Debug, Clone)]
pub struct Conf {
    pub root_folder: String,
    pub extensions: Vec<String>,
    pub require_name_prefix: bool,
    /// 読めなかった理由(既定値で動く)
    pub load_error: String,
}

impl Default for Conf {
    fn default() -> Self {
        Self {
            root_folder: String::new(),
            extensions: DEFAULT_EXTENSIONS.map(String::from).to_vec(),
            require_name_prefix: true,
            load_error: String::new(),
        }
    }
}

/// Python の真偽
pub fn truthy(v: Option<&J>) -> bool {
    match v {
        None | Some(J::Null) => false,
        Some(J::Bool(b)) => *b,
        Some(J::Number(n)) => n.as_f64() != Some(0.0),
        Some(J::String(s)) => !s.is_empty(),
        Some(J::Array(a)) => !a.is_empty(),
        Some(J::Object(o)) => !o.is_empty(),
    }
}

/// `str(値 or "")`
pub fn text_or_empty(v: Option<&J>) -> String {
    v.filter(|v| truthy(Some(v))).map_or_else(String::new, py_str)
}

pub fn load(path: &Path) -> Conf {
    let mut conf = Conf::default();
    let raw = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            conf.load_error = format!("設定ファイルがありません: {}", path.display());
            return conf;
        }
        Err(e) => Err(crate::pyos::error_text(&e, path)),
        Ok(t) => match serde_json::from_str::<J>(t.trim_start_matches('\u{feff}')) {
            Ok(J::Object(o)) => Ok(o),
            Ok(_) => Err("トップレベルがオブジェクトではありません".into()),
            Err(e) => Err(e.to_string()),
        },
    };
    let raw = match raw {
        Ok(o) => o,
        Err(e) => {
            conf.load_error = format!("設定ファイルを読めませんでした ({}): {e}", path.display());
            return conf;
        }
    };
    conf.root_folder = text_or_empty(raw.get("root_folder"));
    if let Some(J::Array(list)) = raw.get("extensions").filter(|v| truthy(Some(v))) {
        conf.extensions = list.iter().map(py_str).filter(|e| !strip(e).is_empty())
            .map(|e| e.to_lowercase().trim_start_matches('.').to_string()).collect();
        let mut sorted = conf.extensions.clone();
        sorted.sort();
        if sorted == OLD_EXTENSIONS {
            conf.extensions = DEFAULT_EXTENSIONS.map(String::from).to_vec();
        }
    }
    conf.require_name_prefix = raw.get("require_name_prefix").is_none_or(|v| truthy(Some(v)));
    conf
}
