//! 画面の覚え(土7。元: `ui_memory.py`。入口と4ツールで同じ物)。
//!
//! 画面の色などの選びと、送っていない書きかけを、ブラウザではなくこの PC のファイルに置く

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde_json::{json, Map, Value as J};

use crate::http::Ask;
use crate::log;
use crate::pyjson::{dumps, dumps_indent};
use crate::pyos::{self, error_text};

const NAME: &str = "ui_memory";
pub const PATH: &str = "/api/ui-memory";
pub const FILENAME: &str = "ui_memory.json";
pub const MAX_VALUE: usize = 60_000;
pub const MAX_BODY: usize = 2_000_000;
pub const MAX_KEYS: usize = 3000;
const SCRIPT: &str = include_str!("texts/ui_memory.js");
const WAIT: Duration = Duration::from_millis(50);

pub type Values = Map<String, J>;

#[derive(Debug)]
pub enum ApplyError {
    Refused(&'static str),
    Io(io::Error),
}

impl From<io::Error> for ApplyError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

pub struct Memory {
    path: PathBuf,
    names: Vec<String>,
    prefixes: Vec<String>,
    theme_key: String,
    one: Mutex<()>,
}

/// 字の数が `n` より多いか
fn longer(text: &str, n: usize) -> bool {
    text.len() > n && text.chars().nth(n).is_some()
}

impl Memory {
    pub fn new(folder: &Path, names: &[&str], prefixes: &[&str], theme_key: &str) -> Self {
        let own = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        Self { path: folder.join(FILENAME), names: own(names), prefixes: own(prefixes), theme_key: theme_key.into(), one: Mutex::new(()) }
    }

    fn known(&self, key: &str) -> bool {
        !longer(key, 300) && (self.names.iter().any(|n| n == key) || self.prefixes.iter().any(|p| key.starts_with(p)))
    }

    /// 知っている名前の値だけ。壊れたファイルは脇へよけて空から始める。**読めなければ断る**(書いて消さないように)
    fn load(&self) -> io::Result<Values> {
        let mut left = 5;
        let bytes = loop {
            match std::fs::read(&self.path) {
                Ok(b) => break b,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Values::new()),
                Err(e) => {
                    left -= 1;
                    if left == 0 {
                        return Err(e);
                    }
                    std::thread::sleep(WAIT);
                }
            }
        };
        if let Ok(J::Object(data)) = serde_json::from_slice(&bytes) {
            return Ok(data.into_iter().filter(|(k, v)| self.known(k) && v.is_string()).collect());
        }
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let aside = self.path.with_file_name(format!("ui_memory.壊れていた.{now}.json"));
        std::fs::rename(&self.path, &aside)?;
        log::warn(NAME, &format!("画面の覚えが壊れていたので脇へよけました: {}", aside.display()));
        Ok(Values::new())
    }

    /// 画面に渡す値(読めなければ空)
    pub fn values(&self) -> Values {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        self.load().unwrap_or_else(|e| {
            log::warn(NAME, &format!("画面の覚えを読めませんでした: {}", error_text(&e, &self.path)));
            Values::new()
        })
    }

    /// `set` = 書く、`take` = 無いときだけ入れる、`remove` = 消す
    pub fn apply(&self, body: &J) -> Result<Values, ApplyError> {
        const SHAPE: ApplyError = ApplyError::Refused("形が違います");
        let body = body.as_object().ok_or(SHAPE)?;
        let empty = J::Object(Map::new());
        let part = |key: &str| {
            let v = body.get(key).unwrap_or(&J::Null);
            // Python の `値 or {}`。空・0・false は「無い」
            let nothing = matches!(v, J::Null | J::Bool(false)) || v.as_str() == Some("") || v.as_f64() == Some(0.0)
                || v.as_array().is_some_and(Vec::is_empty);
            if nothing { &empty } else { v }
        };
        let (put, take) = (part("set").as_object().ok_or(SHAPE)?, part("take").as_object().ok_or(SHAPE)?);
        let none = Vec::new();
        let drop = match body.get("remove") {
            Some(J::Array(a)) => a,
            Some(J::Object(o)) if !o.is_empty() => return Err(SHAPE),
            Some(J::String(s)) if !s.is_empty() => return Err(SHAPE),
            Some(J::Bool(true)) => return Err(SHAPE),
            Some(J::Number(n)) if n.as_f64() != Some(0.0) => return Err(SHAPE),
            _ => &none,
        };
        for (key, value) in put.iter().chain(take) {
            if !self.known(key) {
                return Err(ApplyError::Refused("知らない名前です"));
            }
            if value.as_str().is_none_or(|v| longer(v, MAX_VALUE)) {
                return Err(ApplyError::Refused("大きすぎるか、文字ではありません"));
            }
        }
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        let before = self.load()?;
        let mut data = before.clone();
        for (key, value) in take {
            data.entry(key).or_insert_with(|| value.clone());
        }
        data.extend(put.clone());
        for key in drop.iter().filter_map(J::as_str) {
            data.shift_remove(key);
        }
        if data.len() > MAX_KEYS {
            return Err(ApplyError::Refused("置いてある数が多すぎます"));
        }
        if data != before {
            self.write(&data)?;
        }
        Ok(data)
    }

    fn write(&self, data: &Values) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        pyos::write_synced(&tmp, &dumps_indent(&J::Object(data.clone()), 1))?;
        pyos::replace(&tmp, &self.path, 5, WAIT)
    }

    /// 画面の頭に入れる `<script>`。`theme` は大設定の色の既定([`shell_theme`])
    pub fn tag(&self, token: &str, theme: &str) -> String {
        let theme = if self.theme_key.is_empty() { "" } else { theme };
        let head = json!({"token": token, "path": PATH, "values": self.values(), "names": self.names, "themeKey": self.theme_key, "theme": theme});
        // 字は全部 ASCII に、`<` `>` は画面のタグと混ざらない形に
        let mut text = String::new();
        for c in dumps(&head).chars() {
            match c {
                '<' | '>' => text += &format!("\\u{:04x}", c as u32),
                c if (c as u32) < 0x7f || c == '\u{7f}' => text.push(c),
                c => c.encode_utf16(&mut [0; 2]).iter().for_each(|u| text += &format!("\\u{u:04x}")),
            }
        }
        format!("<script>{}</script>", SCRIPT.replace("__HEAD__", &text))
    }
}

/// `/api/ui-memory` の答え(状態の番号と本文)
pub fn respond(memory: &Memory, ask: &Ask) -> (u16, J) {
    let error = |status: u16, code: &str, message: &str| (status, json!({"error": {"code": code, "message": message}}));
    match ask.method.as_str() {
        "GET" => (200, json!({"values": memory.values()})),
        "POST" if ask.body.len() > MAX_BODY => error(413, "too_large", "大きすぎます"),
        "POST" => match memory.apply(&ask.json(true).unwrap_or_default()) {
            Ok(values) => (200, json!({"values": values})),
            Err(ApplyError::Refused(why)) => error(400, "refused", why),
            Err(ApplyError::Io(e)) => error(500, "write_failed", &format!("この端末に残せませんでした: {e}")),
        },
        _ => error(405, "method", "使えない呼び方です"),
    }
}

/// 大設定の色の既定(`user_settings.json` の `theme_default`)。読めなければ空
pub fn shell_theme(settings: &Path) -> &'static str {
    let read = || -> Option<J> {
        let text = std::fs::read_to_string(settings).ok()?;
        match serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()? {
            J::Object(o) => Some(o.get("theme_default").cloned().unwrap_or(J::Null)),
            _ => None,
        }
    };
    match read() {
        None => "",
        Some(v) if v == "dark" => "dark",
        Some(_) => "light",
    }
}
