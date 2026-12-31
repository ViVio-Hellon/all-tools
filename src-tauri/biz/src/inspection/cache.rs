//! プレビューの控え(`cache/preview`)。元: `repositories/preview_cache.py`。
//!
//! 鍵に「道・更新日時・大きさ・プレビューの設定」を入れるので、点検表を直すと作り直される。
//! 鍵も中身も前の版(Python)と同じ形なので、控えはそのまま使える

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value as J};
use sha1::{Digest, Sha1};

use super::scan::seconds;
use crate::pyjson::dumps;
use crate::pyos::os_text;
use crate::pypath::normcase;

pub const PDF: &str = "application/pdf";
const MAX_ENTRIES: usize = 300;
const MAX_AGE: Duration = Duration::from_secs(14 * 86400);

pub struct Cache {
    pub dir: PathBuf,
    lock: Mutex<()>,
}

pub fn make_key(path: &str, mtime_ns: u128, size: u64, variant: &str) -> String {
    let raw = format!("{}|{mtime_ns}|{size}|{variant}", normcase(path));
    Sha1::digest(raw.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn valid_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Cache {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self { dir: cache_dir.join("preview"), lock: Mutex::new(()) }
    }

    /// 控えの情報。**中身が欠けた控えは無いものとする**(書いたときの大きさと違えば作り直させる)
    pub fn meta(&self, key: &str) -> Option<Map<String, J>> {
        if !valid_key(key) {
            return None;
        }
        let J::Object(meta) = serde_json::from_str(&fs::read_to_string(self.dir.join(format!("{key}.json"))).ok()?).ok()? else {
            return None;
        };
        let found = fs::metadata(self.dir.join(meta.get("file")?.as_str()?)).ok().filter(|m| m.is_file())?;
        meta.get("bytes").is_none_or(|b| b.as_u64() == Some(found.len())).then_some(meta)
    }

    pub fn read(&self, key: &str) -> Option<(Vec<u8>, Map<String, J>)> {
        let meta = self.meta(key)?;
        Some((fs::read(self.dir.join(meta["file"].as_str()?)).ok()?, meta))
    }

    pub fn put(&self, key: &str, data: &[u8], mime: &str, mut meta: Map<String, J>) -> io::Result<Map<String, J>> {
        let ext = match mime {
            "image/png" => ".png",
            "image/svg+xml" => ".svg",
            PDF => ".pdf",
            _ => ".bin",
        };
        let file = format!("{key}{ext}");
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // 動いているあいだに消されても(掃除ソフト・手作業)作り直して続ける
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!("{file}.tmp"));
        fs::write(&tmp, data)?;
        fs::rename(&tmp, self.dir.join(&file))?;
        meta.insert("file".into(), file.into());
        meta.insert("mime".into(), mime.into());
        meta.insert("bytes".into(), data.len().into());
        meta.insert("created".into(), seconds(SystemTime::now()).into());
        let whole = J::Object(meta);
        fs::write(self.dir.join(format!("{key}.json")), os_text(&dumps(&whole)))?;
        let J::Object(meta) = whole else { unreachable!() };
        Ok(meta)
    }

    /// 古いもの・多すぎるものを消す(起動のとき)。消した数
    pub fn prune(&self) -> usize {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let names = || fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut found: Vec<(SystemTime, String)> = names()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.file_name().to_str()?.strip_suffix(".json")?.to_string())))
            .collect();
        found.sort_by(|a, b| b.cmp(a));
        let now = SystemTime::now();
        let old: Vec<String> = found.into_iter().enumerate()
            .filter(|(i, (at, _))| *i >= MAX_ENTRIES || now.duration_since(*at).is_ok_and(|age| age > MAX_AGE))
            .map(|(_, (_, key))| key).collect();
        for e in names() {
            let name = e.file_name();
            if old.iter().any(|key| name.to_string_lossy().starts_with(key)) {
                let _ = fs::remove_file(e.path());
            }
        }
        old.len()
    }
}
