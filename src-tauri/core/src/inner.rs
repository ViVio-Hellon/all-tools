//! exe が受け持つ業務から、そのツールの Python への内側の口(写し・記録を渡す)と、画面の要求の確かめ方

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::Request;
use serde_json::Value;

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
        let headers = vec![
            ("Host".into(), TOOL_HOST.into()),
            ("Content-Type".into(), "application/json".into()),
            (HEADER.into(), self.secret.clone()),
        ];
        let data = body.to_string();
        let failed = match self.bridge.call_with("POST", path, "", headers, data.as_bytes(), TELL_LIMIT) {
            Ok(r) if r.status == 200 => return,
            Ok(r) => r.status.to_string(),
            Err(e) => e,
        };
        self.bridge.shell_log(&format!("Python へ渡せませんでした({path}): {failed}"));
    }

    pub fn follow(&self, body: Value) {
        self.send("/api/inner/follow", &body);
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
