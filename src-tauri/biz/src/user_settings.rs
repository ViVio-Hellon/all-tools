//! この端末の設定ファイル(土5。元: `tools/nippou/nippou/user_settings.py`)。
//!
//! **読めない ≠ 空。** 読めなかったときに書くと、ほかの設定を全部消してしまうので、書かずに断る

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value as J};

use crate::log;
use crate::pyjson::{dumps_indent, py_eq};
use crate::pynum::strip;
use crate::pyos::{self, error_text, file_name};

const NAME: &str = "nippou.user_settings";
const READ_TRIES: u32 = 3;
const READ_WAIT: Duration = Duration::from_millis(100);
const REPLACE_TRIES: u32 = 20;
const REPLACE_WAIT: Duration = Duration::from_millis(50);
/// 前の版の鍵から引き継ぐもの(新しい鍵, 前の鍵)
const INHERITS: [(&str, &str); 2] = [("time_split_shift_enabled", "time_split_enabled"), ("time_split_lot_enabled", "time_split_enabled")];

pub type Values = Map<String, J>;

/// 値が入っているか。空文字は「既定に戻した」印なので入っていない
pub fn is_set(value: Option<&J>) -> bool {
    match value {
        None | Some(J::Null) => false,
        Some(J::String(s)) => !strip(s).is_empty(),
        Some(_) => true,
    }
}

/// この端末の値(配布設定は見ない)
pub fn terminal_value<'a>(key: &str, data: &'a Values) -> Option<&'a J> {
    let older = INHERITS.iter().find(|(k, _)| *k == key).map(|(_, old)| *old);
    [Some(key), older].into_iter().flatten().map(|k| data.get(k)).find(|v| is_set(*v)).flatten()
}

/// 値の出どころ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    None,
    Terminal,
    Site,
}

pub fn origin(mine: Option<&J>, shared: Option<&J>) -> Origin {
    match (is_set(mine), shared) {
        (true, Some(s)) if mine.is_some_and(|m| py_eq(m, s)) => Origin::Site,
        (true, _) => Origin::Terminal,
        (false, Some(_)) => Origin::Site,
        (false, None) => Origin::None,
    }
}

/// 端末の値 → 配布設定。どちらも無ければ端末に書いてあるまま(空文字など)
pub fn get<'a>(key: &str, data: &'a Values, shared: Option<&'a J>) -> Option<&'a J> {
    let mine = data.get(key);
    if is_set(mine) { mine } else { shared.or(mine) }
}

pub struct Settings {
    path: PathBuf,
    one: Mutex<()>,
}

impl Settings {
    pub fn new(path: &Path) -> Self {
        Self { path: path.into(), one: Mutex::new(()) }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 無ければ空。中身が壊れていれば空。**読めなければ理由**
    pub fn load_checked(&self) -> Result<Values, String> {
        let mut left = READ_TRIES;
        let text = loop {
            match pyos::read_text(&self.path) {
                Ok(t) => break t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Values::new()),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    log::warn(NAME, "設定ファイルの中身が読めない形でした(空として扱います)");
                    return Ok(Values::new());
                }
                Err(e) => {
                    left -= 1;
                    if left == 0 {
                        return Err(format!("この端末の設定ファイル({})を読めませんでした: {}", self.path.display(), crate::pyos::open_text(&e, &self.path)));
                    }
                    std::thread::sleep(READ_WAIT);
                }
            }
        };
        match serde_json::from_str(&text) {
            Ok(J::Object(o)) => Ok(o),
            Ok(_) => Ok(Values::new()),
            Err(e) => {
                log::warn(NAME, &format!("設定ファイルの中身が読めない形でした(空として扱います): {e}"));
                Ok(Values::new())
            }
        }
    }

    /// 読めなければ空(見るだけのとき)
    pub fn load_all(&self) -> Values {
        self.load_checked().unwrap_or_else(|e| {
            log::warn(NAME, &format!("{e}(既定値で続行)"));
            Values::new()
        })
    }

    fn change(&self, work: impl FnOnce(&mut Values) -> bool) -> Result<(), String> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = self.load_checked().map_err(|e| format!("{e}。ほかの設定を消さないよう、書きませんでした"))?;
        if work(&mut data) { self.write(data) } else { Ok(()) }
    }

    pub fn save(&self, key: &str, value: J) -> Result<(), String> {
        self.save_many(Values::from_iter([(key.to_string(), value)]))
    }

    /// まとめて書く。ほかの鍵はそのまま残る
    pub fn save_many(&self, values: Values) -> Result<(), String> {
        self.change(|data| {
            data.extend(values);
            true
        })
    }

    pub fn forget(&self, key: &str) -> Result<(), String> {
        self.change(|data| data.shift_remove(key).is_some())
    }

    fn write(&self, data: Values) -> Result<(), String> {
        let go = || -> io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_file_name(format!("{}.{}.tmp", file_name(&self.path), pyos::unique()));
            let done = pyos::write_synced(&tmp, &dumps_indent(&J::Object(data), 2))
                .and_then(|()| pyos::replace(&tmp, &self.path, REPLACE_TRIES, REPLACE_WAIT));
            if done.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            done
        };
        go().map_err(|e| {
            format!("この端末の設定ファイル({})に書けませんでした: {}", self.path.display(), error_text(&e, &self.path))
        })
    }
}
