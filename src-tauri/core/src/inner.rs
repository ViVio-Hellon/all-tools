//! exe が受け持つ業務から、そのツールの Python への内側の口(写し・記録を渡す)と、画面の要求の確かめ方

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use alltools_biz::log;
use axum::http::Request;
use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::relay::TOOL_HOST;

/// 写しが exe から来たことを確かめる合言葉を入れる見出し
pub const HEADER: &str = "X-Alltools-Inner";
/// 渡すのを待つ上限
const TELL_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Line {
    pub bridge: Arc<Bridge>,
    pub secret: String,
    /// まだ受け持っているか(起こし直したあとの Python に、前の写しを渡さない)
    pub alive: Arc<AtomicBool>,
}

impl Line {
    pub fn new(bridge: &Arc<Bridge>, secret: &str) -> Self {
        Self { bridge: bridge.clone(), secret: secret.into(), alive: Arc::new(AtomicBool::new(true)) }
    }

    pub fn send(&self, path: &str, body: &Value) {
        if !self.alive.load(Ordering::SeqCst) {
            return;
        }
        if let Err(failed) = self.ask(path, body) {
            self.bridge.shell_log(&format!("Python へ渡せませんでした({path}): {failed}"));
        }
    }

    /// 渡して、答えの本文を受け取る
    pub fn ask(&self, path: &str, body: &Value) -> Result<Vec<u8>, String> {
        let headers = vec![
            ("Host".into(), TOOL_HOST.into()),
            ("Content-Type".into(), "application/json".into()),
            (HEADER.into(), self.secret.clone()),
        ];
        let data = body.to_string();
        match self.bridge.call_with("POST", path, "", headers, data.as_bytes(), TELL_LIMIT)? {
            r if r.status == 200 => Ok(r.body),
            r => Err(r.status.to_string()),
        }
    }

    pub fn follow(&self, body: Value) {
        self.send("/api/inner/follow", &body);
    }
}

/// 記録を、出た順に Python のログへ渡す列。渡し終えるのを待たない
/// (Python は警告を書くとき「いまの未反映の数」を exe に聞いてくるので、待つと互いに待ち合う)
#[derive(Clone)]
pub struct Logs(Sender<Entry>);
enum Entry {
    Record(Value),
    /// ここまで渡し終えたら知らせる
    Mark(Sender<()>),
}
impl Logs {
    pub fn new(line: Line) -> Self {
        let (tx, rx) = channel();
        thread::spawn(move || {
            for entry in rx {
                match entry {
                    Entry::Record(body) => {
                        if let Err(why) = line.ask("/api/inner/record", &body) {
                            line.bridge.shell_log(&format!("記録(Python へ渡せませんでした: {why}): {} {}", body["level"].as_str().unwrap_or(""), body["text"].as_str().unwrap_or("")));
                        }
                    }
                    Entry::Mark(done) => drop(done.send(())),
                }
            }
        });
        Self(tx)
    }
    /// このあいだの記録を、`trace`(画面の要求の記録番号)を付けて渡す
    pub fn sink(&self, trace: &str) -> log::Local {
        let (tx, trace) = (Mutex::new(self.0.clone()), trace.to_string());
        Arc::new(move |name, level, text| {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Entry::Record(json!({"log": name, "level": level.name(), "trace": trace, "text": text})));
        })
    }
    pub fn flush(&self, limit: Duration) {
        let (tx, rx) = channel();
        if self.0.send(Entry::Mark(tx)).is_ok() {
            let _ = rx.recv_timeout(limit);
        }
    }
}

pub fn head<'a>(request: &'a Request<Vec<u8>>, name: &str) -> &'a str {
    request.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

/// `?a=1&b=2`
pub fn query(request: &Request<Vec<u8>>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes()).into_owned().collect()
}

/// 画面に渡した合言葉が付いているか(見出し、無ければ `?t=`)
pub fn has_token(bridge: &Bridge, request: &Request<Vec<u8>>, query: &[(String, String)]) -> bool {
    bridge.token_is(match head(request, "x-tool-token") {
        "" => query.iter().find(|(k, _)| k == "t").map_or("", |(_, v)| v.as_str()),
        token => token,
    })
}
