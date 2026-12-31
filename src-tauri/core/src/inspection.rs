//! 点検表の業務(`alltools_biz::inspection`)と、画面・点検表の Python とのつなぎ目。
//!
//! ```text
//! 画面 → relay → ここ(探す・一覧・設定・配布設定・プレビュー・印刷)→ 答え
//!                  └ 変わるたびに写しを Python へ(画面の部品・ログ・終わってよいかの確かめのため)
//! ```
//!
//! 受け持つのは、Python が「お願いします」(知らせ `ask`)と言ってきたときだけ。大設定で Python の
//! 処理に戻してあれば言ってこないので、ここは何もせず、要求はこれまでどおり Python へ行く。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alltools_biz::inspection::list::Tell;
use alltools_biz::inspection::out::{fresh_ref, with_request, Out, Refusal};
use alltools_biz::inspection::{Ask, Boot, Business, Reply as Done};
use alltools_biz::pyjson::jsonify;
use axum::http::Request;
use serde_json::{json, Map, Value};

use crate::bridge::{Bridge, Reply, REPLY_TIMEOUT};
use crate::relay::TOOL_HOST;

pub const ID: &str = "inspection";
/// Python に「exe が受け持てる」と伝える環境変数。値は、写しが exe から来たことを確かめる合言葉
pub const ENV: &str = "INSPECTION_RUST";
const INNER: &str = "X-Alltools-Inner";
const STEP: &str = "X-Alltools-Step";
const LOGS: &str = "/api/settings/logs";
/// 写し・記録を渡すのを待つ上限
const TELL_LIMIT: Duration = Duration::from_secs(30);
/// 終わる前に、いまの印刷1件が済むのを待つ上限
const CLOSE_LIMIT: Duration = Duration::from_secs(60);
const FRAME_ANCESTORS: &str = "frame-ancestors 'self' http://127.0.0.1:* http://localhost:*";

/// Python への内側の口
#[derive(Clone)]
struct Line {
    bridge: Arc<Bridge>,
    secret: String,
    /// まだ受け持っているか(起こし直したあとの Python に、前の写しを渡さない)
    alive: Arc<AtomicBool>,
}

impl Line {
    fn send(&self, path: &str, body: &Value) {
        if !self.alive.load(Ordering::SeqCst) {
            return;
        }
        let headers = vec![
            ("Host".into(), TOOL_HOST.into()),
            ("Content-Type".into(), "application/json".into()),
            (INNER.into(), self.secret.clone()),
        ];
        let data = body.to_string();
        let failed = match self.bridge.call_with("POST", path, "", headers, data.as_bytes(), TELL_LIMIT) {
            Ok(r) if r.status == 200 => return,
            Ok(r) => r.status.to_string(),
            Err(e) => e,
        };
        self.bridge.shell_log(&format!("Python へ渡せませんでした({path}): {failed}"));
    }

    fn follow(&self, body: Value) {
        self.send("/api/inner/follow", &body);
    }
}

impl Tell for Line {
    fn status(&self, status: Value) {
        self.follow(json!({"status": status}));
    }
    fn inventory(&self, inventory: Option<Value>) {
        self.follow(json!({"inventory": inventory}));
    }
}

#[derive(Default)]
pub struct Front {
    now: Mutex<Option<(Arc<Business>, Arc<AtomicBool>)>>,
    /// 閉じるのは1つずつ(前の代の Excel を閉じ終えてから、次の代を始める)
    closing: Mutex<()>,
}

impl Front {
    /// Python からの「お願いします」。設定を読み、配布設定・前回の一覧・検索を始める。
    /// `closing` なら、終わる前の後始末(記録を書ける Python が居るうちに、Excel を閉じる)
    pub fn begin(&self, bridge: &Arc<Bridge>, secret: &str, ask: &Value) {
        let line = Line { bridge: bridge.clone(), secret: secret.into(), alive: Arc::new(AtomicBool::new(true)) };
        if ask["closing"] == true {
            self.close("終了", CLOSE_LIMIT);
            return line.follow(json!({"closed": true}));
        }
        let Some(boot) = Boot::read(ask) else {
            return line.follow(json!({"first": true, "problem": "exe と点検表の版が合いません。一式を入れ直してください"}));
        };
        let (record, settings) = (line.clone(), line.clone());
        let business = Arc::new(Business::new(
            boot,
            Out::new(move |r| record.send("/api/inner/record", &r)),
            Box::new(line.clone()),
            move |note| settings.follow(note),
        ));
        self.forget();
        let _one = self.closing.lock().unwrap();
        *self.now.lock().unwrap() = Some((business.clone(), line.alive.clone()));
        let problem = business.start().err().map(|r| format!("{} {}", r.message, r.detail.unwrap_or_default()));
        line.follow(json!({"first": true, "problem": problem}));
    }

    /// 印刷を止め、Excel を閉じる。Python の標準入力を閉じる**前に**呼ぶ
    pub fn close(&self, reason: &str, limit: Duration) {
        let _one = self.closing.lock().unwrap();
        let business = self.now.lock().unwrap().as_ref().map(|(b, _)| b.clone());
        if let Some(business) = business {
            business.close(reason, limit);
        }
    }

    /// Python が終わった・起こし直した。次の「お願いします」まで受け持たない
    pub fn forget(&self) {
        let _one = self.closing.lock().unwrap();
        let gone = self.now.lock().unwrap().take();
        if let Some((business, alive)) = gone {
            alive.store(false, Ordering::SeqCst);
            business.close("点検表の処理が終わった", Duration::from_secs(5));
        }
    }

    /// 画面の要求に答える。受け持ちでなければ `None`(Python へ)。
    ///
    /// `window` でなければ(ブラウザ版)、合言葉を確かめる。**通せない要求も Python へ渡す** ──
    /// 断る文と記録は、これまでどおり Python の1か所で決める
    pub fn answer(&self, bridge: &Arc<Bridge>, secret: &str, window: bool, request: &Request<Vec<u8>>) -> Option<Result<Reply, String>> {
        let (method, path) = (request.method().as_str(), request.uri().path());
        let logs = (method, path) == ("POST", LOGS);
        if !logs && !Business::owns(method, path) {
            return None;
        }
        let business = self.now.lock().unwrap().as_ref().map(|(b, _)| b.clone())?;
        let head = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
        let query: Vec<(String, String)> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes()).into_owned().collect();
        let site = head("sec-fetch-site");
        let given = match head("x-tool-token") {
            "" => query.iter().find(|(k, _)| k == "t").map_or("", |(_, v)| v.as_str()),
            token => token,
        };
        if !matches!(site, "" | "same-origin" | "none") || !(window || bridge.token_is(given)) {
            return None;
        }
        if logs {
            return Some(save_logs(&business, bridge, secret, request));
        }
        let body = match serde_json::from_slice(request.body()) {
            Ok(Value::Object(o)) if head("content-type").to_ascii_lowercase().starts_with("application/json") => o,
            _ => Map::new(),
        };
        let reference = fresh_ref();
        let screen = head("x-screen-id");
        let done = with_request(&reference, screen, || {
            business.answer(&Ask { method, path, query: &query, screen, body }).inspect_err(|r| {
                // 画面がすぐ次を頼んでいて、失敗ではないものは残さない
                if r.code != "SUPERSEDED" {
                    refused(&business, method, path, r);
                }
            })
        });
        Some(Ok(match done {
            Ok(Done::Json(status, v)) => reply(status, &reference, jsonify(&v)),
            Ok(Done::File { data, mime, name }) => file_reply(&reference, data, &mime, name.as_deref()),
            Err(r) => reply(r.status, &reference, jsonify(&error_body(&r, &reference))),
        }))
    }
}

/// ログの設定: 確かめる(Python)→ 保存(ここ)→ 反映(Python)
fn save_logs(business: &Business, bridge: &Arc<Bridge>, secret: &str, request: &Request<Vec<u8>>) -> Result<Reply, String> {
    let step = |name: &str, body: &[u8]| {
        let mut headers: Vec<(String, String)> = request.headers().iter()
            .filter(|(k, _)| !matches!(k.as_str(), "host" | "origin" | "referer" | "content-length"))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string()))).collect();
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case(INNER) && !k.eq_ignore_ascii_case(STEP));
        headers.extend([("Host".into(), TOOL_HOST.into()), (INNER.into(), secret.into()), (STEP.into(), name.into())]);
        bridge.call_with("POST", LOGS, "", headers, body, REPLY_TIMEOUT)
    };
    let checked = step("check", request.body())?;
    if checked.status != 200 {
        return Ok(checked);
    }
    let found: Value = serde_json::from_slice(&checked.body).map_err(|e| e.to_string())?;
    let updates = found["updates"].as_object().cloned().ok_or("ログの設定の形が違います")?;
    let reference = checked.header("x-request-ref").unwrap_or("").to_string();
    let screen = request.headers().get("x-screen-id").and_then(|v| v.to_str().ok()).unwrap_or("");
    if let Err(r) = with_request(&reference, screen, || {
        business.save_logs(updates).inspect_err(|r| refused(business, "POST", LOGS, r))
    }) {
        return Ok(reply(r.status, &reference, jsonify(&error_body(&r, &reference))));
    }
    step("saved", json!({"before_dir": found["before_dir"]}).to_string().as_bytes())
}

/// 断ったことを残す(操作の名前は `/api/settings/logs` → `settings.logs`)
fn refused(business: &Business, method: &str, path: &str, r: &Refusal) {
    let op = path.trim_start_matches("/api/").split("/image/").next().unwrap_or("").split("/pdf/").next().unwrap_or("").replace('/', ".");
    let result = if r.status >= 500 { "ng" } else { "refused" };
    let mut fields = json!({"code": r.code, "message": r.message, "detail": r.detail.as_deref().unwrap_or(""),
                            "status": r.status, "method": method, "path": path});
    if let (Some(o), Some(more)) = (fields.as_object_mut(), &r.context) {
        o.extend(more.as_ref().clone());
    }
    business.out.event(&op, result, fields);
}

fn error_body(r: &Refusal, reference: &str) -> Value {
    let mut error = json!({"code": r.code, "message": r.message, "ref": reference});
    // 思わぬ失敗の理由は、画面には出さない(記録にはある)
    if let Some(detail) = r.detail.as_ref().filter(|_| r.code != "server_error") {
        error["detail"] = detail.as_str().into();
    }
    json!({"error": error})
}

/// 見出しは `app/__init__.py` の `_headers` と同じ
fn reply(status: u16, reference: &str, text: String) -> Reply {
    let headers = heads(reference, "application/json").into_iter()
        .chain([("Cache-Control", "no-store"), ("Pragma", "no-cache"), ("Expires", "0")]);
    Reply { status, headers: headers.map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: text.into_bytes() }
}

/// 絵・PDF。名前(鍵)は中身が変われば変わるので、控えてよい。
/// PDF は**画面の中に出す**(ダウンロードにしない)。名前の日本語は `filename*`(RFC 5987)
fn file_reply(reference: &str, data: Vec<u8>, mime: &str, name: Option<&str>) -> Reply {
    // 字で書かれた形には文字の種類を添える(Flask と同じ)
    let typed = if mime.starts_with("text/") || mime.ends_with("+xml") { format!("{mime}; charset=utf-8") } else { mime.into() };
    let mut headers: Vec<(String, String)> = heads(reference, &typed).into_iter().chain([("Cache-Control", "private, max-age=86400")])
        .map(|(k, v)| (k.to_string(), v.to_string())).collect();
    if let Some(name) = name {
        let quoted: String = format!("{name}.pdf").bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        headers.push(("Content-Disposition".into(), format!("inline; filename=\"preview.pdf\"; filename*=UTF-8''{quoted}")));
    }
    Reply { status: 200, headers, body: data }
}

fn heads<'a>(reference: &'a str, mime: &'a str) -> [(&'a str, &'a str); 5] {
    [
        ("Content-Type", mime),
        ("X-Content-Type-Options", "nosniff"),
        ("Content-Security-Policy", FRAME_ANCESTORS),
        ("Referrer-Policy", "no-referrer"),
        ("X-Request-Ref", reference),
    ]
}
