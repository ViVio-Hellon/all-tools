//! ブラウザ版(`--browser`)だけの受け持ち。
//!
//! 入口と各ツールを、**別々のポート**(127.0.0.1・番号は OS が選ぶ)で受ける。各ツールの画面は
//! `/api/…` のような根元からの経路で書かれているので、1つの宛先の下には並べられない。
//!
//! - 自分の画面からの要求か確かめる(Host・Origin)。**合言葉は足さない** ── 画面が持っている
//!   合言葉(Python が画面に埋めたもの)を、Python がこれまでどおり確かめる
//! - 入口の `/api/health` は exe が答える(ランチャーは exe の pid と比べる)
//! - 各ツールの画面を枠に入れてよいのは、この入口だけ(`frame-ancestors`)
//! - 画面がまだ居るかを見て、居なくなったら終わる

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Request, Response};
use serde_json::{json, Value};

use crate::bridge::{Bridge, Phase};
use crate::catalog::Tool;
use crate::relay::{html, inject_tag, json_error};
use crate::screens::Told;
use crate::shell::Shell;
use crate::{config, control, pages, stopping};

const ALIVE_JS: &str = include_str!("alive.js");
pub const CLOSE_ASK: &str = "/api/close-ask";
pub const ENDED: &str = "日報複合ツールを終了しました。このタブは閉じてください。";

/// このツールの宛先への、このツールの画面からの要求か。
///
/// Host は別の名前でこのPCを指す手口(DNS リバインディング)を、Origin は別のページからの送信を断る。
/// 送信元を隠した要求(Origin: null)は、ブラウザが同じ画面からだと言っているときだけ通す
pub fn allowed(port: u16, headers: &HeaderMap) -> Result<(), (&'static str, &'static str)> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let names = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !names.iter().any(|n| n == text("host")) {
        return Err(("bad_host", "このアドレスからは利用できません"));
    }
    let origin = text("origin");
    let same = origin.is_empty()
        || names.iter().any(|n| origin == format!("http://{n}"))
        || (origin == "null" && text("sec-fetch-site") == "same-origin");
    if !same {
        return Err(("cross_origin", "別のページからは利用できません"));
    }
    Ok(())
}

fn reply_json(status: u16, body: Value) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .header("Cache-Control", "no-store")
        .body(body.to_string().into_bytes())
        .expect("JSON")
}

pub fn query_value(query: &str, key: &str) -> String {
    query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).unwrap_or_default()
}

/// 画面が、このツールの合言葉を持っているか
fn has_token(bridge: &Bridge, request: &Request<Vec<u8>>) -> bool {
    let header = request.headers().get("x-tool-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    bridge.token_is(header) || bridge.token_is(&query_value(request.uri().query().unwrap_or(""), "t"))
}

/// exe が自分で答える口。それ以外は `None`(Python に渡す)
pub fn own(shell: &Arc<Shell>, tool: &Tool, bridge: &Arc<Bridge>, request: &Request<Vec<u8>>) -> Option<Response<Vec<u8>>> {
    let path = request.uri().path();
    let method = request.method().as_str();
    let body = || serde_json::from_slice::<Value>(request.body()).unwrap_or(Value::Null);
    let no_token = || json_error(401, "bad_token", "この画面は無効になりました。日報複合ツールを開き直してください");
    match (method, path) {
        ("GET", "/__alltools__/alive.js") => {
            return Response::builder()
                .header("Content-Type", "text/javascript; charset=utf-8")
                .header("Cache-Control", "no-cache")
                .header("X-Content-Type-Options", "nosniff")
                .body(ALIVE_JS.as_bytes().to_vec())
                .ok();
        }
        ("POST", "/__alltools__/alive") => {
            let v = body();
            let page = v["page"].as_str().unwrap_or("");
            if v["leaving"].as_bool().unwrap_or(false) {
                shell.screens.left(&tool.id, page);
            } else {
                shell.screens.alive(&tool.id, page, v["hidden"].as_bool().unwrap_or(false));
            }
            return Some(reply_json(200, json!({"ok": true})));
        }
        // 看板の画面が、モードを変えたあとに自分の Python だけを起こし直す(窓の `restart_app` と同じ)
        ("POST", pages::RESTART_PATH) => {
            if !has_token(bridge, request) {
                return Some(no_token());
            }
            return Some(match shell.restart_tool(&tool.id, false) {
                Ok(()) => reply_json(200, json!({"ok": true})),
                Err(why) => json_error(500, "restart", &why),
            });
        }
        _ => {}
    }
    if !tool.is_portal() {
        return None;
    }
    match (method, path) {
        // ランチャーと --status が見る。**Python が落ちていても、答えるのは exe**
        ("GET", "/api/health") => Some(reply_json(
            200,
            json!({
                "app_id": config::app_id(), "display_name": config::display_name(), "version": config::version(),
                "edition": "browser", "app_root": shell.root.display().to_string(), "pid": std::process::id(),
                "ready": control::is_ready(),
            }),
        )),
        ("GET", "/api/tools/status") => Some(tools_status(shell, request.uri().query().unwrap_or(""))),
        ("POST", "/api/alive") => {
            let v = body();
            if v["leaving"].as_bool().unwrap_or(false) {
                shell.screens.page_left(v["page"].as_str().unwrap_or(""));
            }
            Some(reply_json(200, json!({"ok": true})))
        }
        ("POST", "/api/close-answer") => {
            if !has_token(bridge, request) {
                return Some(no_token());
            }
            let v = body();
            let left = strings(&v["left"]);
            let taken = shell.screens.answer(v["page"].as_str().unwrap_or(""), v["seq"].as_u64().unwrap_or(0), left);
            Some(reply_json(200, json!({"ok": true, "taken": taken})))
        }
        ("POST", "/api/shutdown") => {
            if !has_token(bridge, request) {
                return Some(no_token());
            }
            Some(quit(shell, body()["force"].as_bool().unwrap_or(false)))
        }
        _ => None,
    }
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// 大きなタブの印: 各ツールの Python が動いているか・終わったか
fn tools_status(shell: &Arc<Shell>, query: &str) -> Response<Vec<u8>> {
    let ids = query_value(query, "ids").replace("%2C", ",").replace("%2c", ",");
    let wanted: Vec<&str> = ids.split(',').filter(|s| !s.is_empty()).collect();
    let tools: Vec<Value> = shell
        .all_bridges()
        .into_iter()
        .filter(|(tool, _)| !tool.is_portal() && (wanted.is_empty() || wanted.contains(&tool.id.as_str())))
        .map(|(tool, bridge)| {
            let phase = bridge.phase();
            json!({"id": tool.id, "running": bridge.launched() && phase == Phase::Started,
                   "ended": bridge.launched() && phase == Phase::Ended})
        })
        .collect();
    reply_json(200, json!({"ok": true, "tools": tools}))
}

/// 画面の「終了」。打ちかけは画面が先に置いてある
fn quit(shell: &Arc<Shell>, force: bool) -> Response<Vec<u8>> {
    if !force {
        let busy = stopping::ask_all(shell, None);
        if !busy.is_empty() {
            let running: Vec<String> = busy.iter().map(|(title, why)| format!("{title}: {why}")).collect();
            let message = format!("{}\n\nそれでも終了しますか?", running.join("\n"));
            return reply_json(409, json!({"stopped": false, "reason": "busy", "running": running, "message": message}));
        }
    }
    let shell = shell.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400)); // 答えを返してから
        shell.screens.end(ENDED);
        stopping::finish_from_screen(&shell, force);
        control::request_exit(0);
    });
    reply_json(200, json!({"stopped": true, "stopping": true, "message": "終了します"}))
}

/// 返す前の仕上げ
pub fn finish(shell: &Arc<Shell>, tool: &Tool, bridge: &Arc<Bridge>, request: &Request<Vec<u8>>, mut reply: Response<Vec<u8>>) -> Response<Vec<u8>> {
    let path = request.uri().path();
    // 「もう一度開く」: 宛先は変わらないので、終わっているツールはここで起こし直しておく
    if tool.is_portal() && request.method() == "POST" && reply.status() == 200 {
        if let Some(id) = path.strip_prefix("/api/tools/").and_then(|p| p.strip_suffix("/open")) {
            if let Some(target) = shell.bridge(id) {
                if target.launched() && target.phase() == Phase::Ended {
                    let _ = shell.restart_tool(id, false);
                } else {
                    target.ensure_started();
                }
            }
        }
    }
    let is_html = reply.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("text/html"));
    if is_html && request.method() == "GET" {
        shell.screens.loading();
        let body = std::mem::take(reply.body_mut());
        *reply.body_mut() = inject_tag(&body, r#"<script src="/__alltools__/alive.js"></script>"#);
    }
    if !tool.is_portal() {
        if let Some(port) = shell.view.port(crate::catalog::PORTAL) {
            reply.headers_mut().remove("x-frame-options");
            let old = reply.headers().get("content-security-policy").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            if let Ok(value) = only_portal(&old, port).parse() {
                reply.headers_mut().insert("content-security-policy", value);
            }
        }
    }
    let _ = bridge;
    reply
}

/// 枠に入れてよい相手を、自分と入口だけにする(ほかの決まりは残す)
fn only_portal(old: &str, port: u16) -> String {
    let mut rules: Vec<String> = old
        .split(';')
        .map(str::trim)
        .filter(|r| !r.is_empty() && !r.to_ascii_lowercase().starts_with("frame-ancestors"))
        .map(str::to_string)
        .collect();
    rules.push(format!("frame-ancestors 'self' http://127.0.0.1:{port} http://localhost:{port}"));
    rules.join("; ")
}

/// `/api/close-ask`(持って待つので、ここだけ非同期)
pub async fn close_ask(shell: &Shell, port: u16, headers: &HeaderMap, query: &str) -> Response<Vec<u8>> {
    if let Err((code, why)) = allowed(port, headers) {
        return json_error(403, code, why);
    }
    let page = query_value(query, "page");
    if page.is_empty() {
        return json_error(400, "no_page", "画面の番号がありません");
    }
    match shell.screens.poll(&page).await {
        Told::Nothing => reply_json(200, json!({"ok": true, "seq": 0})),
        Told::Keep(seq) => reply_json(200, json!({"ok": true, "seq": seq, "silent": true})),
        Told::Ended(message) => reply_json(200, json!({"ok": true, "seq": 0, "ended": true, "message": message})),
    }
}

pub fn too_large() -> Response<Vec<u8>> {
    json_error(413, "too_large", "送ったものが大きすぎます。小さくしてから送ってください")
}

pub fn broken() -> Response<Vec<u8>> {
    html(500, pages::escape("処理できませんでした"))
}

/// 画面が居なくなったら終わる。**処理の途中・書き戻しの途中なら、済むまで待つ**
pub fn watch(shell: Arc<Shell>) {
    thread::spawn(move || {
        let mut last = Instant::now();
        let mut ready = false;
        let mut said_busy = false;
        let mut next_look = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(1));
            shell.screens.tick(last.elapsed());
            last = Instant::now();
            if control::exiting() || shell.is_leaving() {
                continue;
            }
            if !ready {
                ready = control::is_ready() || control::failed();
                shell.screens.begin_waiting(); // 使えるようになってから数える
                continue;
            }
            if !shell.screens.nobody(shell.first_contact()) || Instant::now() < next_look {
                continue;
            }
            if !stopping::ask_all(&shell, None).is_empty() {
                if !said_busy {
                    said_busy = true;
                    crate::logs::info("画面は閉じられましたが、処理の途中なので終わるまで待ちます");
                }
                next_look = Instant::now() + Duration::from_secs(20);
                continue;
            }
            crate::logs::info("画面が居なくなったので終わります");
            stopping::finish_quietly(&shell);
            control::request_exit(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(items: &[(&'static str, &str)]) -> HeaderMap {
        items.iter().map(|(k, v)| (axum::http::HeaderName::from_static(k), v.parse().unwrap())).collect()
    }

    #[test]
    fn 自分の画面からの要求だけ通す() {
        let ok = |items: &[(&'static str, &str)]| allowed(5000, &headers(items)).is_ok();
        assert!(ok(&[("host", "127.0.0.1:5000")]));
        assert!(ok(&[("host", "localhost:5000"), ("origin", "http://localhost:5000")]));
        assert!(!ok(&[]), "Host が無い");
        assert!(!ok(&[("host", "127.0.0.1:5001")]), "ポート違い");
        assert!(!ok(&[("host", "evil.example:5000")]));
        assert!(!ok(&[("host", "127.0.0.1:5000"), ("origin", "http://127.0.0.1:5001")]), "隣のツールの画面");
        assert!(!ok(&[("host", "127.0.0.1:5000"), ("origin", "null")]));
        assert!(ok(&[("host", "127.0.0.1:5000"), ("origin", "null"), ("sec-fetch-site", "same-origin")]));
    }

    #[test]
    fn 枠に入れてよいのは入口だけ() {
        let want = "frame-ancestors 'self' http://127.0.0.1:7 http://localhost:7";
        assert_eq!(only_portal("", 7), want);
        assert_eq!(only_portal("default-src 'self'; frame-ancestors 'self' http://127.0.0.1:*", 7), format!("default-src 'self'; {want}"));
    }
}
