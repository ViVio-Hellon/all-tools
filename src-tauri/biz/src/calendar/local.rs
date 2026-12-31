//! この端末の置き場所・設定・外とのつなぎ(記録・ラインの保存)

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value as J;

use super::sources::{self, text, Values};
use super::view_rights::{self, Rights, Table};
use super::{store, Boot};
use crate::calendar_source_db::{file_checked, find, list_source_files_checked, Backups, Source, SourceError, BACKUP_MIN_INTERVAL};
use crate::inspection::conf::truthy;
use crate::log::{self, Level};
use crate::pyjson::dumps_indent;
use crate::pynum::{py_float, py_int};
use crate::pyos::{self, error_text};
use crate::pystr::casefold;

pub const LINE: &str = "PCライン";
pub const DATA_DIR: &str = "保存用DBフォルダ";
pub const MASTER_DIR: &str = "マスタDBフォルダ";
pub const AUTO_SYNC: &str = "自動同期";
pub const INTERVAL: &str = "自動同期間隔秒";
pub const LOG_DIR: &str = "ログフォルダ";
const DATA_NAME: &str = "連絡帳.sqlite3";
/// 保存用DB ではないもの
const NOT_DATA: [&str; 2] = ["梱包資材マスタ", "カレンダーマスタ"];

/// 控えを残す本数
const KEEP: usize = 10;
const REPLACE_TRIES: u32 = 20;
const REPLACE_WAIT: Duration = Duration::from_millis(50);

/// この部品の外でしかできないこと
pub trait Host: Send + Sync {
    /// ログに1行。書くのは Python(2つのプロセスで書くと、行が欠けることがある)
    fn record(&self, name: &str, level: Level, trace: &str, text: &str);
    /// ログの書き先のいま。`again` なら、設定を読み直して書き先を決め直してから
    fn logs(&self, again: bool) -> Result<J, String>;
}

/// 何もしない(試験・印刷だけ)
pub struct Silent;
impl Host for Silent {
    fn record(&self, _: &str, _: Level, _: &str, _: &str) {}
    fn logs(&self, _: bool) -> Result<J, String> {
        Err("ログの書き先がありません".into())
    }
}

/// 設定ファイルに書けなかった
#[derive(Debug)]
pub enum Broken {
    /// 読めないので、書かずにやめた
    Read(String),
    Write(String),
}
impl From<Broken> for String {
    fn from(e: Broken) -> String {
        let (Broken::Read(t) | Broken::Write(t)) = e;
        t
    }
}

pub struct Local {
    pub boot: Boot,
    pub(super) table: Table,
    /// 設定の「読む → 直す → 書く」を1つにまとめる錠
    saving: Mutex<()>,
    backups: Mutex<Backups>,
    pub host: Arc<dyn Host>,
}

impl Local {
    pub fn new(boot: Boot, host: Arc<dyn Host>) -> Self {
        Self { boot, table: Table::default(), saving: Mutex::default(), backups: Mutex::default(), host }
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
        all().find(|p| p.exists()).or_else(|| all().nth(self.home())).unwrap_or_default()
    }
    pub fn backup_dir(&self) -> Option<PathBuf> {
        self.boot.backups.get(self.home()).cloned()
    }
    /// 書き換える前の控え。取れなくても続ける
    pub fn keep_backup(&self, path: &Path) {
        if let Some(folder) = self.backup_dir() {
            self.backups.lock().unwrap_or_else(|e| e.into_inner()).backup(path, &folder, KEEP, BACKUP_MIN_INTERVAL);
        }
    }

    pub fn connect(&self) -> store::Sql<Connection> {
        store::connect(&self.file("calendar.db"))
    }

    // ---------------------------------------------------------------- 設定(持ち主はここ)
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
    /// 読んで、直して、書く。`work` が false を返したら書かない。読めないときは書かない(ほかの設定を消さない)
    pub fn change(&self, work: impl FnOnce(&mut Values) -> bool) -> Result<(), Broken> {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let mut values = self.conf_checked().map_err(Broken::Read)?;
        if !work(&mut values) {
            return Ok(());
        }
        let path = self.file("settings.json");
        let made = path.with_file_name(format!("settings.{}.tmp", pyos::unique()));
        let put = || {
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new("")))?;
            pyos::write_synced(&made, &dumps_indent(&J::Object(values), 2))?;
            pyos::replace(&made, &path, REPLACE_TRIES, REPLACE_WAIT)
        };
        put().map_err(|e| {
            let _ = std::fs::remove_file(&made);
            Broken::Write(format!("設定ファイルに書けませんでした: {}", error_text(&e, &path)))
        })
    }
    pub fn save(&self, more: Values) -> Result<(), Broken> {
        self.change(|values| {
            values.extend(more);
            true
        })
    }
    pub fn save_line(&self, line: &str) -> Result<(), Broken> {
        self.save(Values::from_iter([(LINE.to_string(), line.into())]))
    }
    pub fn my_line(&self) -> String {
        text(&self.conf(), LINE).into()
    }
    pub fn auto_sync(&self) -> bool {
        self.conf().get(AUTO_SYNC).is_none_or(|v| truthy(Some(v)))
    }
    pub fn interval(&self) -> Duration {
        let given = self.conf().get(INTERVAL).map_or(Some(20), |v| match v {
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

    fn view_place(&self) -> Option<PathBuf> {
        Some(self.master_db().ok()??.with_file_name(view_rights::FILE))
    }
    /// カレンダーマスタ。無ければ作る
    pub fn view_file(&self) -> Option<PathBuf> {
        let path = self.view_place()?;
        if let Err(e) = view_rights::ensure(&path) {
            log::warn("view_rights", &format!("カレンダーマスタを確かめられませんでした: {}", crate::sqlite_toolkit::error_text(&e)));
        }
        path.exists().then_some(path)
    }

    /// この端末の閲覧の決まり(表 → 読めなければプログラムの決まり)
    pub fn rights(&self, my_line: &str) -> Rights {
        match self.table.rows(|| self.view_place()) {
            Some(rows) => view_rights::decide(&rows, my_line, &self.boot.login, &self.boot.pc),
            None => view_rights::fallback(my_line),
        }
    }
}
