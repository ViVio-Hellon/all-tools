//! ブラウザ版が動いているか(元: `launch_guard.py` の `_live_instances`)。
//!
//! ブラウザ版は、開いているモードごとに `runtime/<モード>.lock` を置く。終わらずに残った印は片付け、
//! 書いた本人なのに答えないものは、本人と確かめてから終わらせる

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value as J;

use super::board::mode_name;
use crate::process::{kill, started, started_epoch};
use crate::{log, pyos};

const LOG: &str = "kanban.launch_guard";
const CLEANED: &str = "片付けました。Start.vbs で起動できます";
/// 起動時刻を比べるときの許し(秒)
const SAME_START: f64 = 2.0;
/// ポートを取る前の印を、答えるまで待つ上限(秒)
const STARTING: f64 = 45.0;
/// 書いた本人が答えるのを待つ上限
const NO_ANSWER: Duration = Duration::from_secs(5);
const ASK_LIMIT: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(300);

#[derive(PartialEq, Clone, Copy)]
enum Owner {
    Gone,
    Same,
    Other,
    Unknown,
}

struct Mark {
    path: PathBuf,
    mode: &'static str,
    pid: u32,
    port: u16,
    at: f64,
    process: f64,
}

fn wall() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

impl Mark {
    fn read(path: PathBuf, mode: &'static str) -> Option<Self> {
        let raw = match pyos::read_text(&path) {
            Ok(text) => serde_json::from_str::<J>(&text).map_err(|e| e.to_string()),
            Err(e) if pyos::is_missing(&e) => return None,
            Err(e) => Err(pyos::error_text(&e, &path)),
        };
        // 無くてはならない欄(Python の側と同じ)
        let whole = |v: &J| ["app_id", "mode", "pid", "port", "url", "started_at"].iter().all(|k| v.get(*k).is_some());
        match raw {
            Ok(v) if whole(&v) => Some(Self {
                path, mode, pid: v["pid"].as_u64().unwrap_or(0) as u32, port: v["port"].as_u64().unwrap_or(0) as u16,
                at: v["started_at"].as_f64().unwrap_or(0.0), process: v["process_started"].as_f64().unwrap_or(0.0),
            }),
            other => {
                let why = other.err().unwrap_or_else(|| "欄が足りません".into());
                log::warn(LOG, &format!("ロックを読めませんでした ({}): {why}", path.display()));
                None
            }
        }
    }
    fn again(&self) -> Option<Self> {
        Self::read(self.path.clone(), self.mode)
    }

    /// 印の番号のプログラムが、書いた本人か
    fn owner(&self) -> Owner {
        if self.pid == std::process::id() {
            return Owner::Unknown;
        }
        if started(self.pid).is_none() {
            return Owner::Gone;
        }
        let Some(at) = started_epoch(self.pid) else { return Owner::Other };
        let written = || std::fs::metadata(&self.path).and_then(|m| m.modified()).ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs_f64());
        let same = if self.process != 0.0 {
            (at - self.process).abs() <= SAME_START
        } else {
            // 前の版の印には起動時刻が無い。本人は、印を書く前に起動している
            let Some(written) = written() else { return Owner::Unknown };
            at <= written + SAME_START
        };
        if same { Owner::Same } else { Owner::Other }
    }

    /// 読んだ印がそのままなら消す(あとから立った印は消さない)
    fn remove(&self) -> bool {
        let same = self.again().is_some_and(|now| now.pid == self.pid && now.at == self.at);
        if same {
            match std::fs::remove_file(&self.path) {
                Ok(()) => log::info(LOG, &format!("ロックを消しました: {}", self.mode)),
                Err(e) if pyos::is_missing(&e) => {}
                Err(e) => log::warn(LOG, &format!("ロックを消せませんでした: {}", pyos::error_text(&e, &self.path))),
            }
        }
        same
    }

    fn answers(&self, app_id: &str) -> bool {
        self.port != 0 && health(self.port).is_some_and(|h| h["app_id"] == app_id && h["mode"] == self.mode)
    }

    /// 起動の途中の印が、答えるようになるまで待つ
    fn wait_start(&self, app_id: &str) -> bool {
        let end = Instant::now() + Duration::from_secs_f64((STARTING - (wall() - self.at)).clamp(0.0, STARTING));
        loop {
            let Some(now) = self.again().filter(|now| now.pid == self.pid && started(self.pid).is_some()) else { return false };
            if now.answers(app_id) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            sleep(POLL);
        }
    }

    /// 本人が答えるまで待ち、答えなければ終わらせる。終わらせたら `true`
    fn end_silent(&self, app_id: &str) -> bool {
        let end = Instant::now() + NO_ANSWER;
        loop {
            if self.again().as_ref().unwrap_or(self).answers(app_id) {
                return false;
            }
            if Instant::now() >= end {
                break;
            }
            sleep(POLL);
        }
        log::warn(LOG, &format!("pid={} ({}:{}) が応答しません。終わらせて起動し直します", self.pid, self.mode, self.port));
        let gone = self.owner() == Owner::Same && kill(self.pid) && {
            let end = Instant::now() + NO_ANSWER;
            while started(self.pid).is_some() && Instant::now() < end {
                sleep(Duration::from_millis(50));
            }
            started(self.pid).is_none()
        };
        if !gone {
            log::warn(LOG, &format!("pid={} を終わらせられませんでした", self.pid));
            return false;
        }
        self.remove();
        log::info(LOG, &format!("応答しない前の起動を終わらせました。{CLEANED}"));
        true
    }

    /// 生きているブラウザ版のものか。違えば、ついでに片付ける
    fn live(&self, app_id: &str) -> bool {
        let owner = self.owner();
        let left = match owner {
            Owner::Gone => Some(format!("死んだロックを掃除します: {} (pid={} は不在)", self.mode, self.pid)),
            Owner::Other => Some(format!("残っていた印を片付けます: {} (pid={} は別のプロセスです。起動時刻が合いません)", self.mode, self.pid)),
            _ => None,
        };
        if let Some(text) = left {
            log::info(LOG, &text);
            if self.remove() {
                log::info(LOG, CLEANED);
            }
            return false;
        }
        if self.port == 0 {
            if self.wait_start(app_id) {
                return true;
            }
            if owner == Owner::Same && wall() - self.at > STARTING && self.end_silent(app_id) {
                return false;
            }
            log::info(LOG, &format!("{} は起動の途中です (pid={})。二重に立てないため合流します", self.mode, self.pid));
            return true;
        }
        if self.answers(app_id) {
            return true;
        }
        if owner == Owner::Same {
            return !self.end_silent(app_id);
        }
        log::info(LOG, &format!("pid={} は生きているが {}:{} は自分ではない", self.pid, self.mode, self.port));
        self.remove();
        false
    }
}

/// `GET /api/health` の答え
fn health(port: u16) -> Option<J> {
    let mut line = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), ASK_LIMIT).ok()?;
    line.set_read_timeout(Some(ASK_LIMIT)).ok()?;
    line.set_write_timeout(Some(ASK_LIMIT)).ok()?;
    line.write_all(format!("GET /api/health HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let (mut got, mut part, end) = (Vec::new(), [0; 8192], Instant::now() + ASK_LIMIT);
    while let Ok(n) = line.read(&mut part) {
        got.extend_from_slice(&part[..n]);
        if n == 0 || got.len() > 1_000_000 || Instant::now() >= end {
            break;
        }
    }
    let at = got.windows(4).position(|w| w == b"\r\n\r\n")?;
    serde_json::from_slice(&got[at + 4..]).ok()
}

/// 動いているブラウザ版(`現場モード pid=1234`)。無ければ `None`
pub fn running(runtime: &[PathBuf], app_id: &str) -> Option<String> {
    for mode in [super::desk::SITE, super::desk::WAREHOUSE, super::desk::VIEW] {
        for dir in runtime {
            let found = Mark::read(dir.join(format!("{mode}.lock")), mode).filter(|m| m.live(app_id));
            if let Some(m) = found.filter(|m| m.pid != std::process::id()) {
                return Some(format!("{} pid={}", mode_name(mode), m.pid));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 残った印は片付け_本人が答えていれば動いているとみる() {
        let dir = std::env::temp_dir().join(format!("kanban_marks_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("warehouse.lock");
        let put = |pid: u32, at: f64, port: u16| {
            std::fs::write(&path, json!({"app_id": "x", "mode": "warehouse", "pid": pid, "port": port, "url": "", "started_at": 1.0, "process_started": at}).to_string()).unwrap();
        };
        let dirs = [dir.clone()];
        let mut child = std::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" }).args(if cfg!(windows) { ["-n", "60", "127.0.0.1"].as_slice() } else { &["60"] })
            .stdout(std::process::Stdio::null()).spawn().unwrap();
        let at = started_epoch(child.id()).unwrap();
        put(child.id(), at - 100.0, 1);
        assert_eq!(running(&dirs, "x"), None, "番号の使い回し");
        assert!(!path.exists() && started(child.id()).is_some());

        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        put(child.id(), at, server.local_addr().unwrap().port());
        std::thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let _ = c.read(&mut [0; 2048]);
            c.write_all(b"HTTP/1.0 200 OK\r\n\r\n{\"app_id\": \"x\", \"mode\": \"warehouse\"}").unwrap();
        });
        assert_eq!(running(&dirs, "x"), Some(format!("倉庫モード pid={}", child.id())));
        assert!(path.exists());

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(running(&dirs, "x"), None, "居ない");
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
