//! 記録(動作のログ・出来事)と、断り方。
//!
//! **ログのファイルに書くのは、まだ Python。** 2つのプロセスが同じファイルに書くと行が欠けうるので、
//! ここの記録は順番どおりに Python へ渡して、書いてもらう(記録そのものの切り替えは 点3)

use std::cell::RefCell;
use std::sync::Mutex;

use chrono::{Local, NaiveDateTime};
use serde_json::{json, Map, Value as J};

use crate::log::Level;

pub type Fields = Map<String, J>;

/// 業務として断るときの種類・文(元: `errors.py` の `ApiError`)
#[derive(Debug, Clone)]
pub struct Refusal {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    /// 画面には出さず、出来事の記録にだけ残すもの(対象の点検表・道など)
    pub context: Option<Box<Fields>>,
}

impl Refusal {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into(), detail: None, context: None }
    }

    pub fn detail(mut self, text: impl Into<String>) -> Self {
        self.detail = Some(text.into()).filter(|t| !t.is_empty());
        self
    }

    pub fn context(mut self, fields: J) -> Self {
        if let J::Object(o) = fields {
            self.context.get_or_insert_default().extend(o);
        }
        self
    }

    /// 思わぬ失敗。画面には決まった文だけを出し、理由は記録に残す
    pub fn server(why: impl Into<String>) -> Self {
        Self::new(500, "server_error", "処理中に問題が起きました。ログを確認してください").detail(why)
    }
}

thread_local! {
    /// いま答えている要求の番号と、画面の番号
    static NOW: RefCell<(String, String)> = const { RefCell::new((String::new(), String::new())) };
}

/// この要求に答えているあいだだけ、番号を覚える
pub fn with_request<T>(reference: &str, screen: &str, work: impl FnOnce() -> T) -> T {
    let before = NOW.with(|n| n.replace((reference.into(), screen.into())));
    let done = work();
    NOW.with(|n| n.replace(before));
    done
}

/// いま答えている要求の番号と、画面の番号
pub fn current() -> (String, String) {
    NOW.with(|n| n.borrow().clone())
}

/// いま答えている要求の番号(無ければ空)
pub fn current_ref() -> String {
    NOW.with(|n| n.borrow().0.clone())
}

/// 問い合わせ番号 `月日-時分-4文字`。同じ1分の中で同じ番号を2度出さない(元: `event_log.new_ref`)
pub fn new_ref(now: NaiveDateTime, mut pick: impl FnMut(usize) -> usize) -> String {
    const LETTERS: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
    static ISSUED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let head = now.format("%m%d-%H%M-").to_string();
    let mut used = ISSUED.lock().unwrap_or_else(|e| e.into_inner());
    used.retain(|r| r.starts_with(&head));
    let mut made = String::new();
    for _ in 0..64 {
        made = head.clone() + &(0..4).map(|_| LETTERS[pick(LETTERS.len())] as char).collect::<String>();
        if !used.contains(&made) {
            break;
        }
    }
    used.push(made.clone());
    made
}

/// くじ(番号を散らすだけ。秘密には使わない)
pub fn random_below(n: usize) -> usize {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u8(0);
    (h.finish() % n as u64) as usize
}

pub fn fresh_ref() -> String {
    new_ref(Local::now().naive_local(), random_below)
}

type Send = Box<dyn Fn(J) + std::marker::Send + Sync>;

/// 記録の渡し先
pub struct Out {
    send: Send,
}

impl Out {
    pub fn new(send: impl Fn(J) + std::marker::Send + Sync + 'static) -> Self {
        Self { send: Box::new(send) }
    }

    /// 動作のログ1行。`name` は `app.settings` など
    pub fn log(&self, name: &str, level: Level, text: impl AsRef<str>) {
        (self.send)(json!({"log": name, "level": level.name(), "text": text.as_ref()}));
    }

    pub fn info(&self, name: &str, text: impl AsRef<str>) {
        self.log(name, Level::Info, text);
    }

    pub fn warn(&self, name: &str, text: impl AsRef<str>) {
        self.log(name, Level::Warning, text);
    }

    /// 出来事1件(元: `event_log.record`)。`fields` は `message` `code` `detail` `why` も入れてよい
    pub fn event(&self, op: &str, result: &str, fields: J) {
        let (reference, screen) = NOW.with(|n| n.borrow().clone());
        (self.send)(json!({"event": op, "result": result, "ref": reference, "screen": screen, "fields": fields}));
    }
}
