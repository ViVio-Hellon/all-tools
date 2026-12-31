//! `config/inspection.json`(業務の設定)。元: `settings_service.py` の `load_inspection_config`。

use std::path::Path;

use serde_json::Value as J;

use crate::pyjson::py_str;
use crate::pynum::{py_float, strip};

pub const DEFAULT_EXTENSIONS: [&str; 6] = ["xlsm", "xlsx", "xls", "doc", "docx", "docm"];
/// 前の版の既定。設定ファイルがこれのままなら Word も足して読む
const OLD_EXTENSIONS: [&str; 3] = ["xls", "xlsm", "xlsx"];

/// Excel・Word の設定(`excel`)
#[derive(Debug, Clone, PartialEq)]
pub struct Office {
    /// `auto` / `vbscript` / `dummy`(模擬)
    pub backend: String,
    pub disable_macros: bool,
    pub block_password_prompt: bool,
    pub preview_timeout_sec: u64,
    pub print_item_timeout_sec: u64,
    pub exit_grace_sec: u64,
    /// 使わなくなった Excel を残しておく秒数(0 = 毎回閉じる)
    pub keep_alive_sec: u64,
    pub printer_look: bool,
    pub scale: f64,
    pub max_pixels: u32,
    pub max_rows: u32,
    pub max_cols: u32,
    /// この PC で開いたままのその点検表を、保存せずに閉じてから開く(原紙・印刷だけ)
    pub close_open_copy: bool,
    pub word_pdf: bool,
    /// PDF に入れるページ数の上限(0 = 全ページ)
    pub word_max_pages: u32,
}

impl Default for Office {
    fn default() -> Self {
        Self {
            backend: "auto".into(), disable_macros: true, block_password_prompt: true, preview_timeout_sec: 90,
            print_item_timeout_sec: 180, exit_grace_sec: 15, keep_alive_sec: 120, printer_look: false, scale: 2.0,
            max_pixels: 3200, max_rows: 40, max_cols: 16, close_open_copy: true, word_pdf: true, word_max_pages: 20,
        }
    }
}

/// 数でなければ既定、範囲の外は端(元: `_clamp`)
fn clamp(v: Option<&J>, default: f64, low: f64, high: f64) -> f64 {
    let number = match v {
        Some(J::Bool(b)) => Some(f64::from(u8::from(*b))),
        Some(J::Number(n)) => n.as_f64(),
        Some(J::String(s)) => py_float(s),
        _ => None,
    };
    match number {
        None => default,
        // Python の max(low, min(high, nan)) は high
        Some(n) if n.is_nan() || n > high => high,
        Some(n) => n.max(low),
    }
}

impl Office {
    fn read(raw: Option<&J>) -> Self {
        let d = Self::default();
        let at = |k: &str| raw.and_then(|r| r.get(k));
        let yes = |k: &str, default: bool| at(k).map_or(default, |v| truthy(Some(v)));
        let whole = |k: &str, default: u64, low: f64, high: f64| clamp(at(k), default as f64, low, high) as u64;
        Self {
            backend: at("backend").map_or(d.backend, |v| py_str(v).to_lowercase()),
            disable_macros: yes("disable_macros", d.disable_macros),
            block_password_prompt: yes("block_password_prompt", d.block_password_prompt),
            preview_timeout_sec: whole("preview_timeout_sec", d.preview_timeout_sec, 10.0, 3600.0),
            print_item_timeout_sec: whole("print_item_timeout_sec", d.print_item_timeout_sec, 10.0, 3600.0),
            exit_grace_sec: whole("excel_exit_grace_sec", d.exit_grace_sec, 1.0, 120.0),
            keep_alive_sec: whole("keep_alive_sec", d.keep_alive_sec, 0.0, 1800.0),
            printer_look: at("preview_appearance").is_some_and(|v| py_str(v).to_lowercase() == "printer"),
            scale: clamp(at("preview_scale"), d.scale, 0.5, 4.0),
            max_pixels: whole("preview_max_pixels", d.max_pixels.into(), 400.0, 10000.0) as u32,
            max_rows: whole("preview_max_rows", d.max_rows.into(), 1.0, 10000.0) as u32,
            max_cols: whole("preview_max_cols", d.max_cols.into(), 1.0, 1000.0) as u32,
            close_open_copy: yes("close_open_copy", d.close_open_copy),
            word_pdf: yes("word_preview_pdf", d.word_pdf),
            word_max_pages: whole("word_preview_max_pages", d.word_max_pages.into(), 0.0, 1000.0) as u32,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Conf {
    pub root_folder: String,
    pub extensions: Vec<String>,
    pub require_name_prefix: bool,
    pub office: Office,
    pub max_copies: u32,
    /// 読めなかった理由(既定値で動く)
    pub load_error: String,
}

impl Default for Conf {
    fn default() -> Self {
        Self {
            root_folder: String::new(),
            extensions: DEFAULT_EXTENSIONS.map(String::from).to_vec(),
            require_name_prefix: true,
            office: Office::default(),
            max_copies: 100,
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
    conf.office = Office::read(raw.get("excel").filter(|v| v.is_object()));
    conf.max_copies = clamp(raw.get("print").and_then(|p| p.get("max_copies")), 100.0, 1.0, 999.0) as u32;
    conf
}
