//! テストモード(元: `test_mode.py`)。この間に保存した直は、テストデータになる

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use crate::log;

const NAME: &str = "nippou.test_mode";
pub const BAND: &str = "テストモード(この間に保存した直はテストデータです)";
pub const MARK: &str = "テスト";

#[derive(Clone, Default)]
pub struct TestMode {
    pub active: bool,
    pub since: String,
    pub terminal: String,
    pub login: String,
}

/// 出来事の記録に残すこと
pub struct Note {
    pub message: String,
    pub action: &'static str,
    pub since: String,
}

pub fn who_text(pc: &str, login: &str) -> String {
    let or = |t: &str| if t.is_empty() { "(不明)".to_string() } else { t.into() };
    format!("PC {} / ログインID {}", or(pc), or(login))
}

impl TestMode {
    /// もう入っていれば何もしない
    pub fn enter(&mut self, pc: &str, login: &str, now: NaiveDateTime) -> Option<Note> {
        if self.active {
            return None;
        }
        *self = Self { active: true, since: super::hand::iso(now), terminal: pc.into(), login: login.into() };
        log::warn(NAME, &format!("テストモードに入りました pc={pc} login={login}"));
        Some(Note { message: "テストモードに入りました(この間に作った直はテストデータになります)".into(), action: "test_mode_on", since: String::new() })
    }

    pub fn leave(&mut self, why: &str) -> Option<Note> {
        let before = std::mem::take(self);
        before.active.then(|| {
            log::warn(NAME, &format!("テストモードを抜けました pc={} login={} since={} {why}", before.terminal, before.login, before.since));
            let why = if why.is_empty() { String::new() } else { format!("({why})") };
            Note { message: format!("テストモードを抜けました{why}"), action: "test_mode_off", since: before.since }
        })
    }

    pub fn json(&self) -> J {
        json!({"active": self.active, "since": self.since, "since_text": self.since.chars().take(16).collect::<String>().replace('T', " "), "terminal": self.terminal, "login": self.login,
            "band": if self.active { BAND } else { "" }})
    }
}
