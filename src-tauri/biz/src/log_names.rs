//! 日報のログの名前と置き場所(土4。元: `tools/nippou/nippou/log_names.py`)

use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};

use crate::pynum::is_space;

pub const TOOL_ID: &str = "nippou";
pub const EXPORT_DIR: &str = "書き出し";
pub const EVENT_PREFIX: &str = "nippou_出来事_";
pub const NOTE_PREFIX: &str = "nippou_なぜなぜ_";
/// 前の版の名前(読むだけ)
pub const LEGACY_EVENT_PREFIX: &str = "出来事_";
pub const LEGACY_NOTE_PREFIX: &str = "なぜなぜ_";

/// ファイル名に使えない字と空白を `_` に(続いた分は1つ)
pub fn safe(name: &str) -> String {
    let mut out = String::new();
    let mut before = false;
    for c in name.chars() {
        let bad = is_space(c) || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if !bad {
            out.push(c);
        } else if !before {
            out.push('_');
        }
        before = bad;
    }
    let cut = out.trim_matches('_');
    if cut.is_empty() { "端末".into() } else { cut.into() }
}

pub fn tool_dir(base: &Path) -> PathBuf {
    base.join(TOOL_ID)
}

pub fn text_log_name(terminal: &str) -> String {
    format!("nippou_動作記録_{}.log", safe(terminal))
}

pub fn launch_log_name(role: &str, terminal: &str) -> String {
    let stem = Path::new(role).file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let kind = match role {
        "launcher.log" => "起動",
        "guard.log" => "起動監視",
        _ if stem.is_empty() => "起動",
        _ => &stem,
    };
    format!("nippou_{kind}_{}.log", safe(terminal))
}

pub fn event_name(day: NaiveDate, terminal: &str) -> String {
    format!("{EVENT_PREFIX}{}_{}.jsonl", day.format("%Y-%m-%d"), safe(terminal))
}

pub fn note_name(terminal: &str) -> String {
    format!("{NOTE_PREFIX}{}.jsonl", safe(terminal))
}

pub fn export_name(now: NaiveDateTime) -> String {
    format!("nippou_エラー一覧_{}.csv", now.format("%Y%m%d_%H%M%S"))
}

/// 探す場所と名前の頭(いまの置き方 → 前の版の置き方)
pub fn event_places(base: &Path) -> [(PathBuf, &'static str); 2] {
    [(tool_dir(base), EVENT_PREFIX), (base.into(), LEGACY_EVENT_PREFIX)]
}

pub fn note_places(base: &Path) -> [(PathBuf, &'static str); 2] {
    [(tool_dir(base), NOTE_PREFIX), (base.into(), LEGACY_NOTE_PREFIX)]
}

/// 名前に入っている日付
pub fn event_date(name: &str) -> Option<NaiveDate> {
    let rest = name.strip_prefix("nippou_").unwrap_or(name).strip_prefix(LEGACY_EVENT_PREFIX)?;
    let day = rest.get(..10)?;
    let shape = day.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if !shape || !rest[10..].starts_with('_') || day.starts_with("0000") {
        return None;
    }
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}
