//! この端末の設定と、取り込み元の置き場所(元: `calendar_app/settings.py` `config.py` `sources.py`)。
//! 書くのは `local.rs`

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value as J};

use crate::calendar_source_db::{find, Source};
use crate::log;
use crate::pynum::strip;
use crate::pyos::{abspath, error_text, read_text};

const NAME: &str = "settings";
const READ_TRIES: u32 = 3;
const READ_WAIT: Duration = Duration::from_millis(100);
const MASTER: &str = "梱包資材マスタ.sqlite3";

pub type Values = Map<String, J>;

/// 無い・中身が壊れているなら空。**あるのに読めなければ**理由
pub fn load(path: &Path) -> Result<Values, String> {
    for attempt in 1.. {
        let text = match read_text(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Values::new()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => String::new(),
            Err(e) if attempt >= READ_TRIES => return Err(format!("設定ファイル({})を読めませんでした: {}", path.display(), error_text(&e, path))),
            Err(_) => {
                std::thread::sleep(READ_WAIT);
                continue;
            }
        };
        return Ok(match serde_json::from_str(&text) {
            Ok(J::Object(values)) => values,
            Ok(_) => Values::new(),
            Err(_) => {
                log::warn(NAME, &format!("設定ファイルの中身が読めない形でした(空として扱います): {}", path.display()));
                Values::new()
            }
        });
    }
    unreachable!()
}

pub fn text<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).and_then(J::as_str).unwrap_or("")
}

/// 変わらない置き場所(始めるときに Python から受け取る)
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// 相対の道の起点(カレンダーのフォルダ)
    pub app_dir: PathBuf,
    /// `~` が指す所
    pub home: PathBuf,
    /// 端末で決めていないときの保存用DB・マスタDB のフォルダ(環境変数)
    pub data_dir: String,
    pub master_dir: String,
}

impl Places {
    /// 打たれた道を、実際に見に行く道にする。空なら None
    pub fn resolve(&self, given: &str) -> Option<PathBuf> {
        let trimmed = Some(strip(given).trim_matches('"')).filter(|t| !t.is_empty())?;
        let path = self.expand(trimmed);
        Some(if path.is_absolute() || trimmed.starts_with("\\\\") { path } else { abspath(&self.app_dir.join(path)) })
    }

    /// `Path.expanduser()`
    pub fn expand(&self, given: &str) -> PathBuf {
        match given.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => {
                self.home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
            }
            _ => PathBuf::from(given),
        }
    }

    fn folder(&self, values: &Values, key: &str, default: &str) -> Option<PathBuf> {
        self.resolve(text(values, key)).or_else(|| self.resolve(default))
    }

    /// 保存用DB のフォルダ。決まっていなければ None
    pub fn data_folder(&self, values: &Values) -> Option<PathBuf> {
        self.folder(values, "保存用DBフォルダ", &self.data_dir)
    }

    /// マスタDB。フォルダに届かなければ断る(保存用のフォルダの古いマスタを使わない)
    pub fn master_folder(&self, values: &Values) -> Option<PathBuf> {
        self.folder(values, "マスタDBフォルダ", &self.master_dir)
    }

    pub fn master_db(&self, values: &Values) -> Source<Option<PathBuf>> {
        for folder in [self.master_folder(values), self.data_folder(values)].into_iter().flatten() {
            if let Some(found) = find(&folder, MASTER, true)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}
