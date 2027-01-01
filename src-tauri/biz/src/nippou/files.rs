//! 参照するファイルの様子(元: `presenters/settings.py` の `file_views`)。マスタ管理と、設定の「ファイルの状態」が使う

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::text;
use crate::access_bridge::is_sqlite;
use crate::connection::{connect_readonly, file_state};
use crate::log;
use crate::pyos;
use crate::pypath::parent_text;
use crate::source_db::{names, Copier};

const NAME: &str = "nippou.presenters.settings";
/// 動かない中身(ファイルの名前・使い道・表の説明)。見本は `日8_画面_表の字.json`
pub static TEXTS: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../texts/nippou_master.json")).unwrap_or_default());
/// 「共有へ保存」の書き先
pub const WRITE_TARGET: &str = "access_db";

#[derive(Clone, Default)]
pub struct FileView {
    /// 動かない中身。`key` `label` `source_key` `source_label` `uses` …
    pub about: J,
    pub path: PathBuf,
    /// `sqlite3` か `access`
    pub kind: &'static str,
    pub exists: bool,
    pub size: u64,
    pub readable: bool,
    pub copied_to: String,
    pub copied_at: String,
    pub tables: Vec<String>,
    pub error: String,
    pub writable: bool,
    /// 数秒後に、もう一度確かめる
    pub recheck: bool,
    pub unreadable: bool,
    pub checked_at: String,
}

impl FileView {
    pub fn key(&self) -> &str {
        text(&self.about, "key")
    }
    pub fn is_write_target(&self) -> bool {
        self.key() == WRITE_TARGET
    }
    /// 画面に出す形
    pub fn json(&self) -> J {
        let about = |name: &str| text(&self.about, name);
        json!({"key": self.key(), "label": about("label"), "path": self.shown(), "name": pyos::file_name(&self.path), "kind": self.kind, "exists": self.exists, "size": self.size, "readable": self.readable, "copied_to": self.copied_to,
            "copied_at": self.copied_at, "tables": self.tables, "error": self.error, "is_write_target": self.is_write_target(), "writable": self.writable, "source_key": about("source_key"), "source_label": about("source_label"),
            "directory": parent_text(&self.shown()), "uses": self.about["uses"], "recheck": self.recheck, "unreadable": self.unreadable, "checked_at": self.checked_at})
    }
    pub fn shown(&self) -> String {
        self.path.display().to_string()
    }
}

fn place(conf: &Conf, key: &str) -> PathBuf {
    let first = |all: Vec<PathBuf>| all.into_iter().next().unwrap_or_default();
    match key {
        WRITE_TARGET => conf.access_db(),
        "lot" => first(conf.lot_paths()),
        "hiki" => first(conf.hiki_paths()),
        "order" => first(conf.order_paths()),
        "coil" => conf.coil_path(),
        "material" => conf.material(),
        "transmission" => conf.transmission(),
        _ => conf.vc_master(),
    }
}

/// 全部のファイル。出す順
pub fn views(conf: &Conf, copier: &Copier, now: NaiveDateTime) -> Vec<FileView> {
    TEXTS["files"].as_array().into_iter().flatten().map(|about| view(conf, copier, about, now)).collect()
}
/// 1つのファイル。知らない鍵なら `None`
pub fn view_of(conf: &Conf, copier: &Copier, key: &str, now: NaiveDateTime) -> Option<FileView> {
    TEXTS["files"].as_array()?.iter().find(|about| about["key"] == key).map(|about| view(conf, copier, about, now))
}

fn view(conf: &Conf, copier: &Copier, about: &J, now: NaiveDateTime) -> FileView {
    let path = place(conf, text(about, "key"));
    let mut v = FileView { about: about.clone(), kind: if is_sqlite(&path) { "sqlite3" } else { "access" }, checked_at: now.format("%H:%M:%S").to_string(), path, ..FileView::default() };
    let found = file_state(&v.path).map_err(|e| e.to_string())
        .and_then(|there| if there { std::fs::metadata(&v.path).map(|m| (true, m.len())).map_err(|e| pyos::error_text(&e, &v.path)) } else { Ok((false, 0)) });
    match found {
        Ok((there, size)) => (v.exists, v.size) = (there, size),
        Err(why) => {
            log::warn(NAME, &format!("{} を確かめられませんでした(数秒後に確かめ直します): {why}", text(about, "label")));
            (v.unreadable, v.recheck, v.error) = (true, true, why);
            return v;
        }
    }
    let lite = v.kind == "sqlite3";
    if v.is_write_target() {
        v.writable = lite;
        if !v.exists {
            v.error = if lite { "まだありません(初回の保存で作られます)" } else { "ファイルがありません" }.into();
        } else if !lite {
            v.readable = true;
        } else {
            match connect_readonly(&v.path, Duration::from_secs(5)).map_err(|e| e.to_string()).and_then(|conn| names(&conn, "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")) {
                Ok(mut all) => {
                    all.retain(|t| !t.starts_with("sqlite_"));
                    all.sort();
                    (v.tables, v.readable) = (all, true);
                }
                Err(why) => v.error = why,
            }
        }
        return v;
    }
    if !v.exists {
        v.recheck = v.path.parent().is_some_and(|p| p.is_dir());
        v.error = "ファイルがありません".into();
    } else if !lite {
        v.readable = true;
    } else {
        let probe = copier.probe(&v.path);
        v.readable = probe.ok();
        (v.copied_to, v.copied_at, v.tables, v.error) = (probe.copied_to, probe.copied_at, probe.tables, probe.error);
    }
    v
}

/// ファイルと、中の表の説明
pub fn notes(tables: &[String]) -> J {
    tables.iter().map(|t| json!({"table": t, "note": TEXTS["notes"][t].as_str().unwrap_or("")})).collect()
}
