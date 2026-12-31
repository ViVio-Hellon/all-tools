//! この端末の置き場所・設定・外とのつなぎ(記録・ラインの保存)

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;

use super::sources::{self, text, Values};
use super::view_rights::{self, Rights, Table};
use super::{store, Boot};
use crate::calendar_source_db::{file_checked, find, list_source_files_checked, Source, SourceError};
use crate::inspection::conf::truthy;
use crate::log::{self, Level};
use crate::pynum::{py_float, py_int};
use crate::pystr::casefold;

pub const DATA_DIR: &str = "保存用DBフォルダ";
const DATA_NAME: &str = "連絡帳.sqlite3";
/// 保存用DB ではないもの
const NOT_DATA: [&str; 2] = ["梱包資材マスタ", "カレンダーマスタ"];

/// この部品の外でしかできないこと
pub trait Host: Send + Sync {
    /// ログに1行。書くのは Python(2つのプロセスで書くと、行が欠けることがある)
    fn record(&self, name: &str, level: Level, trace: &str, text: &str);
    /// ラインの設定を保存する(設定ファイルの持ち主は、台帳の 暦3 まで Python)
    fn save_line(&self, line: &str) -> Result<(), String>;
}

/// 何もしない(試験・印刷だけ)
pub struct Silent;
impl Host for Silent {
    fn record(&self, _: &str, _: Level, _: &str, _: &str) {}
    fn save_line(&self, _: &str) -> Result<(), String> {
        Err("設定を保存する所がありません".into())
    }
}

pub struct Local {
    pub boot: Boot,
    table: Table,
    pub host: Arc<dyn Host>,
}

impl Local {
    pub fn new(boot: Boot, host: Arc<dyn Host>) -> Self {
        Self { boot, table: Table::default(), host }
    }

    /// このあいだの記録を、カレンダーのログへ渡す
    pub fn logged<T>(&self, trace: &str, work: impl FnOnce() -> T) -> T {
        let (host, trace) = (self.host.clone(), trace.to_string());
        log::with(Arc::new(move |name, level, text| {
            if level > Level::Debug {
                host.record(name, level, &trace, text);
            }
        }), work)
    }

    /// いま使っている `data` フォルダ(先にあるほう)。何番目か
    fn home(&self) -> usize {
        self.boot.homes.iter().position(|h| h.join("calendar.db").exists() || h.join("settings.json").exists()).unwrap_or(0)
    }
    pub(super) fn file(&self, name: &str) -> PathBuf {
        let all = || self.boot.homes.iter().map(|h| h.join(name));
        all().find(|p| p.exists()).or_else(|| all().next()).unwrap_or_default()
    }
    pub fn backup_dir(&self) -> Option<PathBuf> {
        self.boot.backups.get(self.home()).cloned()
    }

    pub fn connect(&self) -> store::Sql<Connection> {
        store::connect(&self.file("calendar.db"))
    }

    // ---------------------------------------------------------------- 設定(読むだけ)
    pub fn conf_checked(&self) -> Result<Values, String> {
        sources::load(&self.file("settings.json"))
    }
    /// 読めなければ空(書くときは使わない)
    pub fn conf(&self) -> Values {
        self.conf_checked().unwrap_or_else(|e| {
            log::warn("settings", &e);
            Values::new()
        })
    }
    pub fn my_line(&self) -> String {
        text(&self.conf(), "PCライン").into()
    }
    pub fn auto_sync(&self) -> bool {
        self.conf().get("自動同期").is_none_or(|v| truthy(Some(v)))
    }
    pub fn interval(&self) -> Duration {
        let given = self.conf().get("自動同期間隔秒").map_or(Some(20), |v| match v {
            serde_json::Value::String(t) => py_int(t),
            serde_json::Value::Bool(b) => Some((*b).into()),
            other => py_float(&other.to_string()).map(|f| f as i64),
        });
        Duration::from_secs(given.unwrap_or(20).max(5) as u64)
    }

    /// 保存用DB のフォルダとして打たれた字(無ければ、前の版のファイルの道)
    pub fn folder_text(&self) -> Result<String, String> {
        let values = self.conf_checked()?;
        let given = [text(&values, DATA_DIR), &self.boot.places.data_dir, text(&values, "Access保存用DBパス")];
        let found = given.into_iter().find(|t| !t.is_empty()).unwrap_or("").to_string();
        Ok(found)
    }

    fn conf_for_search(&self) -> Source<Values> {
        self.conf_checked().map_err(|e| SourceError::Unreadable(format!(
            "この端末の設定ファイルを読めないため、取り込み元の置き場所が分かりません。少しして自動でやり直します。({e})")))
    }

    /// 保存用DB(連絡帳)を探す。次の候補へ進むのは、前の候補が無いと確かめたときだけ
    pub fn data_db(&self) -> Source<Option<PathBuf>> {
        let values = self.conf_for_search()?;
        if let Some(folder) = self.boot.places.data_folder(&values) {
            if let Some(found) = find(&folder, DATA_NAME, true)? {
                return Ok(Some(found));
            }
            let stem = |p: &PathBuf| p.file_stem().map_or_else(String::new, |s| casefold(&s.to_string_lossy()));
            if let Some(found) = list_source_files_checked(&folder)?.into_iter().find(|p| !NOT_DATA.contains(&stem(p).as_str())) {
                log::info("sources", &format!("保存用DBとして {} を使います", crate::pyos::file_name(&found)));
                return Ok(Some(found));
            }
        }
        let legacy = text(&values, "Access保存用DBパス");
        if !legacy.is_empty() {
            if let Some(found) = file_checked(&PathBuf::from(legacy))? {
                log::info("sources", &format!("旧設定のフルパスを使います: {legacy}"));
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    pub fn master_db(&self) -> Source<Option<PathBuf>> {
        self.boot.places.master_db(&self.conf_for_search()?)
    }

    /// この端末の閲覧の決まり(表 → 読めなければプログラムの決まり)
    pub fn rights(&self, my_line: &str) -> Rights {
        let place = || Some(self.master_db().ok()??.with_file_name(view_rights::FILE));
        match self.table.rows(place) {
            Some(rows) => view_rights::decide(&rows, my_line, &self.boot.login, &self.boot.pc),
            None => view_rights::fallback(my_line),
        }
    }
}
