//! 日報の動作の記録(土4。元: `tools/nippou/nippou/logging_setup.py` の書き方と、Python の `RotatingFileHandler`)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::NaiveDateTime;

use crate::log::Level;
use crate::pyos::{os_text, unlink, with_suffix};

pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
pub const BACKUPS: u32 = 5;

/// 1行の形(`日時,ミリ秒 <tab> 重さ <tab> 名前 <tab> 文`)
pub fn line(at: NaiveDateTime, level: Level, name: &str, message: &str) -> String {
    format!("{}\t{}\t{name}\t{message}", at.format("%Y-%m-%d %H:%M:%S,%3f"), level.name())
}

/// 大きくなったら `.1` `.2` … へ送る記録
pub struct RotatingLog {
    path: PathBuf,
    max_bytes: u64,
    backups: u32,
    one: Mutex<()>,
}

impl RotatingLog {
    pub fn new(path: &Path, max_bytes: u64, backups: u32) -> Self {
        Self { path: path.into(), max_bytes, backups, one: Mutex::new(()) }
    }

    /// 1件足す。**開いたままにしない**(Python と同じファイルに書く間、送りを邪魔しないように)
    pub fn write(&self, text: &str) -> std::io::Result<()> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        // Python は、足す分を字の数で数える
        if size > 0 && size + text.chars().count() as u64 + 1 >= self.max_bytes {
            self.roll()?;
        }
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&self.path)?;
        f.write_all(os_text(&format!("{text}\n")).as_bytes())
    }

    fn roll(&self) -> std::io::Result<()> {
        let old = |n: u32| with_suffix(&self.path, &format!(".{n}"));
        for n in (1..self.backups).rev() {
            if old(n).exists() {
                unlink(&old(n + 1))?;
                std::fs::rename(old(n), old(n + 1))?;
            }
        }
        unlink(&old(1))?;
        std::fs::rename(&self.path, old(1))
    }
}
