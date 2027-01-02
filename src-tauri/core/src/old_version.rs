//! 1.5.139 までのブラウザ版(Python が待ち受ける)を見つけて、止める。入れ替えたその日にだけ要る
//!
//! その版は、手元の領域の `runtime/portal.lock` に番号と合言葉を書き、`/api/shutdown` で止まる。
//! 途中の処理があれば断る(409)。**答えの読み方と待つ長さは、その版の `process_manager.py` と同じ**

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::{config, instance, process};

/// 番号の範囲(印を読めないとき)
const PORTS: std::ops::RangeInclusive<u16> = 8700..=8709;
const EXIT_WAIT: Duration = Duration::from_secs(15);
const FORCE_WAIT: Duration = Duration::from_secs(6);

/// 動いている前の版
#[derive(Debug, Clone, PartialEq)]
struct Old {
    port: u16,
    pid: u32,
    /// 止めるときに要る合言葉。印を読めなければ空
    token: String,
}

/// 印のありそうな所(Microsoft Store 版の Python は、別の場所に書いている)
fn roots() -> Vec<PathBuf> {
    let local = config::local_root();
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    alltools_biz::home::all_roots("ALLTOOLS_LOCAL_DIR", &name, &local)
}

/// 127.0.0.1 へ1回訊く。(状態, 本文)
fn ask(port: u16, method: &str, path: &str, token: &str, body: &str, limit: Duration) -> Option<(u16, Value)> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(limit));
    let request = format!("{method} {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Tool-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).ok()?;
    let mut text = Vec::new();
    let _ = stream.take(256 * 1024).read_to_end(&mut text);
    let text = String::from_utf8_lossy(&text);
    let (head, body) = text.split_once("\r\n\r\n")?;
    Some((head.split_whitespace().nth(1)?.parse().ok()?, serde_json::from_str(body).unwrap_or(Value::Null)))
}

/// その番号で待ち受けているのが、この日報複合ツールなら、その pid
fn health(port: u16, app_id: &str) -> Option<u32> {
    let (_, v) = ask(port, "GET", "/api/health", "", "", Duration::from_secs(2))?;
    (v["app_id"].as_str() == Some(app_id)).then(|| v["pid"].as_u64())?.and_then(|p| u32::try_from(p).ok())
}

fn look(roots: &[PathBuf], app_id: &str) -> Option<Old> {
    let marked = roots.iter().find_map(|root| {
        let mark: Value = serde_json::from_str(&std::fs::read_to_string(root.join("runtime").join("portal.lock")).ok()?).ok()?;
        let port = u16::try_from(mark["port"].as_u64()?).ok()?;
        Some(Old { port, pid: health(port, app_id)?, token: mark["token"].as_str().unwrap_or("").into() })
    });
    marked.or_else(|| PORTS.into_iter().find_map(|port| Some(Old { port, pid: health(port, app_id)?, token: String::new() })))
}

/// 動いていれば(番号, pid)
pub fn find() -> Option<(u16, u32)> {
    look(&roots(), &config::app_id()).map(|old| (old.port, old.pid))
}

/// 止める。前の版が動いていなければ `None`。(理由の1行, 0 止めた / 3 処理中 / 1 そのほか)
pub fn stop(force: bool) -> Option<(String, i32)> {
    if let Some(old) = look(&roots(), &config::app_id()) {
        return Some(end(&old, force, EXIT_WAIT, |pid| process::started(pid).is_none()));
    }
    (instance::running(&config::app_id(), &config::local_root()) == instance::DESKTOP)
        .then(|| ("前の版の窓(日報複合ツール.exe)が動いています。窓の × か「終了」で閉じてください。".into(), 1))
}

fn end(old: &Old, force: bool, wait: Duration, gone: impl Fn(u32) -> bool) -> (String, i32) {
    let gone_within = |limit: Duration| {
        let end = Instant::now() + limit;
        while !gone(old.pid) {
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    };
    let answer = ask(old.port, "POST", "/api/shutdown", &old.token, &json!({"force": force}).to_string(), Duration::from_secs(10));
    let (status, body) = answer.unwrap_or((0, Value::Null));
    let text = |key: &str| body[key].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
    let done = ("日報複合ツール(ブラウザ版)を止めました".to_string(), 0);
    if status == 409 && !force {
        let said = match text("reason").as_str() {
            "asking" if gone_within(wait) => return done,
            "asking" => "日報複合ツールの画面で、閉じる前の確認をしています(画面を見て答えてください。済めば自分で終わります)".into(),
            "refused" if !text("message").is_empty() => text("message"),
            _ if !text("line").is_empty() => text("line"),
            _ => {
                let running: Vec<&str> = body["running"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                if running.is_empty() { "実行中の処理があります".into() } else { format!("実行中の処理があります: {}", running.join("、")) }
            }
        };
        return (said, 3);
    }
    if status == 200 || force {
        if gone_within(if force { FORCE_WAIT.min(wait) } else { wait }) {
            return done;
        }
        if !force {
            return ("日報複合ツールの入口がまだ終わっていません(終わるのを待っています)".into(), 3);
        }
        kill(old.pid);
        if gone_within(Duration::from_secs(5)) {
            return done;
        }
        return (format!("日報複合ツールの入口を止められませんでした(pid={})", old.pid), 1);
    }
    (format!("前の版の日報複合ツールが停止の頼みに答えません(pid={})。その画面の「終了」で閉じてください。", old.pid), 1)
}

/// 強制。**本人が /api/health で答えた pid だけ**を、孫ごと止める
fn kill(pid: u32) {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        c
    } else {
        let mut c = std::process::Command::new("kill");
        c.args(["-9", &pid.to_string()]);
        c
    };
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // 窓を出さない
    let _ = command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    const APP: &str = "test.old-version";

    /// 前の版の入口の代わり。`/api/shutdown` に `answer` で答え、届いた要求を覚える
    fn server(answer: (u16, Value)) -> (Old, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let keep = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut raw = vec![0u8; 4096];
                let n = stream.read(&mut raw).unwrap_or(0);
                let text = String::from_utf8_lossy(&raw[..n]).into_owned();
                let (status, body) = if text.starts_with("GET /api/health") { (200, json!({"app_id": APP, "pid": 4321})) } else { answer.clone() };
                keep.lock().unwrap().push(text);
                let _ = write!(stream, "HTTP/1.0 {status} X\r\nContent-Type: application/json\r\n\r\n{body}");
            }
        });
        (Old { port, pid: 4321, token: "合言葉".into() }, seen)
    }

    #[test]
    fn 印から見つけて合言葉を付けて止める() {
        let (old, seen) = server((200, json!({"stopped": true})));
        let root = std::env::temp_dir().join(format!("alltools_old_{}", std::process::id()));
        std::fs::create_dir_all(root.join("runtime")).unwrap();
        std::fs::write(root.join("runtime/portal.lock"), json!({"port": old.port, "pid": 4321, "token": "合言葉"}).to_string()).unwrap();
        let found = look(&[root.join("無い"), root.clone()], APP).unwrap();
        assert_eq!(found, old);
        assert_eq!(look(std::slice::from_ref(&root), "ほかのアプリ"), None, "番号を別のプログラムが使っている");
        assert_eq!(end(&found, false, Duration::from_secs(1), |_| true).1, 0);
        let last = seen.lock().unwrap().last().unwrap().clone();
        assert!(last.starts_with("POST /api/shutdown") && last.contains("X-Tool-Token: 合言葉") && last.ends_with(r#"{"force":false}"#), "{last}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn 処理中なら止めずに3_訊いている途中なら終わるまで待つ() {
        let short = Duration::from_millis(300);
        let busy = json!({"reason": "busy", "running": ["日報: 取り込み"]});
        assert_eq!(end(&server((409, busy)).0, false, short, |_| false), ("実行中の処理があります: 日報: 取り込み".into(), 3));
        let refused = json!({"reason": "refused", "message": "画面で「閉じない」が\n選ばれました"});
        assert_eq!(end(&server((409, refused)).0, false, short, |_| false), ("画面で「閉じない」が 選ばれました".into(), 3));
        let asking = (409, json!({"reason": "asking"}));
        assert_eq!(end(&server(asking.clone()).0, false, short, |_| false).1, 3);
        let gone = Arc::new(AtomicBool::new(false));
        let later = gone.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            later.store(true, Ordering::SeqCst);
        });
        assert_eq!(end(&server(asking).0, false, Duration::from_secs(5), |_| gone.load(Ordering::SeqCst)).1, 0);
    }

    #[test]
    fn 終わらなければ3_答えなければ1() {
        let short = Duration::from_millis(200);
        assert_eq!(end(&server((200, json!({}))).0, false, short, |_| false).1, 3);
        assert_eq!(end(&server((403, json!({}))).0, false, short, |_| false).1, 1);
    }
}
