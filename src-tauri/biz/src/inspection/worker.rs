//! 処理プログラム(cscript + `excel_worker.vbs`)を1つ起こして使い回す。元: `excel_service.py` の `VbsExcelBackend`。
//!
//! 標準入出力の1行コマンドでやり取りする(決まりは `excel_worker.vbs` の頭)。値は UTF-16 の16進で送るので、
//! 行は ASCII だけ。**ファイルは受け渡さない。**
//!
//! Excel の起動と終了は数秒かかるので、処理のあとも `keep_alive_sec` のあいだ残す。
//! Word は処理のたびに終える(利用者がダブルクリックした文書を、こちらの Word で開いてしまうため)

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value as J};
use sha1::{Digest, Sha1};

use super::conf::Office;
use super::out::Out;
use super::proc::{identity, pid_from_hwnd, terminate_verified, wait_for_exit, window_texts, Identity, Registry};
use super::words::{app_label, console_text, explain_errno, message_for, stage_label, Kind};
use crate::pyjson::{py_repr, py_str};
use crate::pystr::head;

const NAME: &str = "app.excel";

/// Excel・Word の処理の失敗
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub detail: String,
}

impl Failure {
    pub fn new(code: &str, detail: impl Into<String>, kind: Option<Kind>) -> Self {
        Self { code: code.into(), message: message_for(code, kind).into(), detail: detail.into() }
    }
}

/// 値 → UTF-16 の1単位を4桁の16進。改行は入れない(1行1項目のため)
pub fn to_hex(value: &str) -> String {
    value.replace(['\r', '\n'], " ").encode_utf16().map(|u| format!("{u:04X}")).collect()
}

pub fn from_hex(text: &str) -> String {
    let units: Option<Vec<u16>> = (text.is_ascii() && text.len().is_multiple_of(4))
        .then(|| (0..text.len()).step_by(4).map(|i| u16::from_str_radix(&text[i..i + 4], 16).ok()).collect()).flatten();
    units.map_or_else(|| text.into(), |u| String::from_utf16_lossy(&u))
}

fn whole(text: Option<&&str>) -> i64 {
    text.and_then(|t| t.parse().ok()).unwrap_or(0)
}

/// 起こしてある処理プログラム
struct Process {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    lines: Mutex<Receiver<String>>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Process {
    fn start(command: &[String], dir: &Path) -> std::io::Result<Self> {
        let mut c = Command::new(&command[0]);
        c.args(&command[1..]).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = c.spawn()?;
        let (stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let (send, lines) = channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            while matches!(reader.read_until(b'\n', &mut raw), Ok(n) if n > 0) {
                let line = String::from_utf8_lossy(&raw).trim().to_string();
                raw.clear();
                if !line.is_empty() && send.send(line).is_err() {
                    break;
                }
            }
        });
        let kept = Arc::new(Mutex::new(Vec::new()));
        let keep = kept.clone();
        thread::spawn(move || {
            let mut all = Vec::new();
            let _ = stderr.read_to_end(&mut all);
            *keep.lock().unwrap() = all;
        });
        let stdin = Mutex::new(child.stdin.take());
        Ok(Self { child: Mutex::new(child), stdin, lines: Mutex::new(lines), stderr: kept })
    }

    fn pid(&self) -> u32 {
        self.child.lock().unwrap().id()
    }

    fn send(&self, text: &str) {
        if let Some(w) = self.stdin.lock().unwrap().as_mut() {
            let _ = w.write_all(format!("{text}\r\n").as_bytes()).and_then(|()| w.flush());
        }
    }

    fn close_stdin(&self) {
        self.stdin.lock().unwrap().take();
    }

    fn alive(&self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }

    fn kill(&self) {
        let _ = self.child.lock().unwrap().kill();
    }

    fn wait(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while self.alive() {
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn stderr_text(&self) -> String {
        console_text(&self.stderr.lock().unwrap()).trim().into()
    }
}

/// 使い回している処理プログラムと、その中の Excel(と、いま開いている Word)
pub struct Session {
    process: Process,
    cscript: Option<Identity>,
    pub excel: Option<Identity>,
    pub word: Option<Identity>,
    /// いまの Word は利用者がすでに開いていたもの(`WORDSHARED`)。覚えない・止めない
    word_shared: bool,
    jobs: u32,
    printer: String,
}

impl Session {
    pub fn send(&self, text: &str) {
        self.process.send(text);
    }
}

/// 1件の処理の結果
#[derive(Debug, Default)]
pub struct Outcome {
    pub results: Map<String, J>,
    logs: Vec<String>,
    pub finish: Option<i64>,
    pub timed_out: bool,
    stderr: String,
    elapsed_ms: u64,
    /// 最後に始めた段階。応答が無くなったとき、どこで止まったか
    stage: String,
    /// 応答が無くなったとき Excel / Word が出していた窓
    windows: Vec<String>,
}

fn joined(parts: impl IntoIterator<Item = String>, by: &str) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(by)
}

impl Outcome {
    pub fn get(&self, key: &str) -> &str {
        self.results.get(key).and_then(J::as_str).unwrap_or("")
    }

    pub fn item(&self, index: usize, key: &str) -> &str {
        self.get(&format!("item.{index}.{key}"))
    }

    /// 「なぜ失敗したか」の手がかり(細部が何も無いとき用)
    pub fn summary(&self) -> String {
        let fatal = if self.get("fatal.message").is_empty() { self.get("fatal.code") } else { self.get("fatal.message") };
        let end = match self.finish {
            Some(code) => format!("VBScript 終了コード {code}"),
            None if !self.stage.is_empty() => format!("止まった所: {}", stage_label(&self.stage)),
            None => String::new(),
        };
        joined([fatal.into(), end, self.logs.last().cloned().unwrap_or_default(), head(&self.stderr, 300).into()], " / ")
    }

    /// 応答が無くなったときの手がかり: 止まった所と、そのとき出ていた窓
    fn stuck(&self) -> String {
        let place = if self.stage.is_empty() { String::new() } else { format!("止まった所: {}", stage_label(&self.stage)) };
        let windows = if !self.windows.is_empty() {
            format!("出ていた窓: {}", self.windows.join(" ／ "))
        } else if self.timed_out {
            "出ていた窓: (見つからず)".into()
        } else {
            String::new()
        };
        joined([place, windows], " / ")
    }

    /// Excel / Word の返答(文・エラー番号とその意味)と、失敗した所
    pub fn detail(&self, index: usize) -> String {
        let step = self.item(index, "step");
        joined([self.item(index, "message").into(), explain_errno(self.item(index, "errno")),
                if step.is_empty() { String::new() } else { format!("(失敗した所: {})", stage_label(step)) }], " ").trim().into()
    }

    /// 止まった所を先に付けた細部
    pub fn stuck_detail(&self, rest: String) -> String {
        joined([self.stuck(), rest], " / ")
    }

    /// 記録に残す、処理全体の失敗の種類と文
    fn failure(&self, app: &str) -> (String, String) {
        let kind = Some(if app == "Word" { Kind::Word } else { Kind::Excel });
        let fatal = self.get("fatal.code");
        if !fatal.is_empty() {
            let said = self.get("fatal.message");
            return (fatal.into(), if said.is_empty() { message_for(fatal, kind).into() } else { said.into() });
        }
        if self.timed_out {
            return ("TIMEOUT".into(), format!("{app} が応答しませんでした"));
        }
        let Some(finish) = self.finish else {
            return ("WORKER_FAILED".into(), format!("{app} を操作する処理プログラムが途中で終わりました"));
        };
        let first = self.results.iter().filter_map(|(k, v)| {
            let index: i64 = k.strip_prefix("item.")?.strip_suffix(".code")?.parse().ok()?;
            v.as_str().filter(|c| !c.is_empty()).map(|c| (index, c.to_string()))
        }).min_by_key(|(i, _)| *i);
        match first {
            Some((_, code)) => (code.clone(), message_for(&code, kind).into()),
            None => ("WORKER_FAILED".into(), format!("処理プログラムが失敗を返しました(終了コード {finish})")),
        }
    }
}

/// 処理プログラムからの1行(`COPIED 1` など)に答える
pub type Handler<'a> = &'a mut dyn FnMut(&str, &[&str], &Session);

pub struct Machine {
    pub office: Office,
    /// 起こす命令(cscript と `excel_worker.vbs`)
    command: Vec<String>,
    worker: PathBuf,
    /// 起動したときの `excel_worker.vbs`。途中で入れ替えられたら、古い exe と組み合わせない
    digest: Option<Vec<u8>>,
    pub registry: Arc<Registry>,
    pub out: Arc<Out>,
    printer: fn() -> String,
    session: Mutex<Option<Session>>,
    /// 使われなければ閉じる約束の番号(次の処理が始まれば、前の約束は無効)
    promise: AtomicU64,
}

fn digest(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok().map(|b| Sha1::digest(b).to_vec())
}

/// 設定で決まる、どの処理にも付ける指示
fn base(office: &Office) -> Map<String, J> {
    let yes = |b: bool| J::from(u8::from(b));
    let J::Object(o) = json!({
        "disable_macros": yes(office.disable_macros),
        "open_password": if office.block_password_prompt { "__isp_no_password__" } else { "" },
        "close_open_copy": yes(office.close_open_copy),
    }) else { unreachable!() };
    o
}

impl Machine {
    pub fn new(office: Office, command: Vec<String>, worker: PathBuf, registry: Arc<Registry>, out: Arc<Out>, printer: fn() -> String) -> Arc<Self> {
        let digest = digest(&worker);
        Arc::new(Self { office, command, worker, digest, registry, out, printer, session: Mutex::new(None), promise: AtomicU64::new(0) })
    }

    fn hold(&self) -> MutexGuard<'_, Option<Session>> {
        let held = self.session.lock().unwrap_or_else(|e| e.into_inner());
        self.promise.fetch_add(1, Ordering::SeqCst);
        held
    }

    fn grace(&self) -> Duration {
        Duration::from_secs(self.office.exit_grace_sec)
    }

    pub fn run(self: &Arc<Self>, mode: &str, params: J, handler: Handler, limit_sec: u64) -> Result<Outcome, Failure> {
        if !self.worker.is_file() {
            return Err(Failure::new("WORKER_FAILED", format!("{} が見つかりません", self.worker.display()), None));
        }
        self.run_held(&mut self.hold(), mode, params, handler, limit_sec)
    }

    /// Excel を先に起動しておく。起動済みなら残す時間を延ばすだけ
    pub fn warm_up(self: &Arc<Self>) -> Result<(), Failure> {
        let mut held = self.hold();
        if held.as_ref().is_some_and(|s| s.process.alive()) {
            self.promise_close();
            return Ok(());
        }
        self.out.info(NAME, "Excelを先に起動しておきます(点検表が選ばれたため)");
        self.run_held(&mut held, "selftest", json!({}), &mut |_, _, _| {}, 60).map(|_| ())
    }

    fn open(&self) -> Result<Session, Failure> {
        if digest(&self.worker) != self.digest {
            return Err(Failure::new("APP_UPDATED", format!("{} が起動後に変わりました", self.worker.display()), None));
        }
        let process = Process::start(&self.command, self.worker.parent().unwrap_or(Path::new(".")))
            .map_err(|e| Failure::new("WORKER_FAILED", format!("cscript.exe を起動できません: {e}"), None))?;
        let pid = process.pid();
        let cscript = identity(pid);
        if let Some(me) = &cscript {
            self.registry.add(me, "cscript:session");
        }
        self.out.info(NAME, format!("Excel処理プログラムを起動しました pid={pid}"));
        Ok(Session { process, cscript, excel: None, word: None, word_shared: false, jobs: 0, printer: (self.printer)() })
    }

    fn run_held(self: &Arc<Self>, held: &mut Option<Session>, mode: &str, params: J, handler: Handler, limit_sec: u64) -> Result<Outcome, Failure> {
        let started = Instant::now();
        let mut job = Map::from_iter([("mode".to_string(), J::from(mode))]);
        job.extend(base(&self.office));
        if let J::Object(more) = params {
            job.extend(more);
        }
        if held.as_ref().is_some_and(|s| !s.process.alive()) {
            self.close(held, true, "処理プログラムが終わっていた");
        }
        // **Excel は起動したときのプリンターへ印刷する。** 替わっていたら起動し直す
        if held.as_ref().is_some_and(|s| s.printer != (self.printer)()) {
            self.close(held, false, "既定のプリンターが替わった");
        }
        if held.is_none() {
            *held = Some(self.open()?);
        }
        let session = held.as_mut().expect("開いたところ");
        let reused = session.jobs > 0;
        session.jobs += 1;
        session.word_shared = false;
        let kinds = job.iter().filter(|(k, _)| k.starts_with("kind.")).map(|(_, v)| if v == "word" { Kind::Word } else { Kind::Excel });
        let app = app_label(kinds);
        self.out.info(NAME, format!("Excel処理開始 mode={mode} 件数={} {}", job.get("count").map_or("-".into(), py_str),
                                    if reused { "(起動済みの Excel を使用)" } else { "" }));
        for (key, value) in &job {
            session.send(&format!("SET {key} {}", to_hex(&py_str(value))));
        }
        session.send("ENDJOB");

        let mut done = Outcome::default();
        let mut ended = false;
        let mut arrived: Option<i64> = None;
        loop {
            let got = session.process.lines.lock().unwrap().recv_timeout(Duration::from_secs(limit_sec));
            let line = match got {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    done.timed_out = true;
                    self.out.log(NAME, crate::log::Level::Error, format!("Excelが {limit_sec} 秒応答しないため処理を中断します mode={mode}"));
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    ended = true;
                    break;
                }
            };
            let parts: Vec<&str> = line.split_whitespace().collect();
            let (command, args) = (parts[0].to_ascii_uppercase(), &parts[1..]);
            match command.as_str() {
                "EXCEL" if !args.is_empty() => {
                    if let Some(new) = self.track(whole(args.first()), Kind::Excel) {
                        if let Some(old) = session.excel.replace(new.clone()).filter(|o| o.pid != new.pid) {
                            self.registry.remove(old.pid); // 前の Excel は終わっていた
                        }
                    }
                }
                "STAGE" => done.stage = args.first().unwrap_or(&"").to_string(),
                "WORDSHARED" => self.word_shared(session),
                "WORDPID" if !args.is_empty() => {
                    if !session.word_shared {
                        let word = self.identify_word(whole(args.first()));
                        self.adopt_word(session, word);
                    }
                }
                "WORD" if !args.is_empty() => {
                    // 利用者の Word の窓は覚えない(覚えると後始末で止めてしまう)
                    let known = session.word.as_ref().is_some_and(|w| pid_from_hwnd(whole(args.first())) == Some(w.pid));
                    if !session.word_shared && !known {
                        let word = self.track(whole(args.first()), Kind::Word);
                        self.adopt_word(session, word);
                    }
                }
                "WORDBYE" => {
                    self.word_closed(session, args.first() != Some(&"0"));
                    session.word_shared = false;
                }
                "WORDLOST" => {
                    let place = args.first().map_or_else(|| done.stage.clone(), |s| s.to_string());
                    self.word_lost(session, &place);
                }
                "RETRY" => {
                    self.out.warn(NAME, format!("Word が途中で終わったため、起こし直して {} 件目をもう一度やります", args.first().unwrap_or(&"?")));
                    handler(&command, args, session);
                }
                "FINISH" => {
                    done.finish = Some(whole(args.first()));
                    done.stage.clear();
                    break;
                }
                "RESULT" if !args.is_empty() => {
                    let value = args.get(1).map_or_else(String::new, |t| from_hex(t));
                    if args[0] == "log" {
                        done.logs.push(value);
                    } else {
                        done.results.insert(args[0].into(), value.into());
                    }
                }
                "JOB" => arrived = Some(whole(args.first())),
                "READY" | "OPENED" | "BYE" => {}
                _ => handler(&command, args, session),
            }
        }

        if let Some(n) = arrived.filter(|n| *n < job.len() as i64 && !done.results.contains_key("fatal.code")) {
            done.results.insert("fatal.code".into(), "JOB_READ_FAILED".into());
            done.results.insert("fatal.message".into(), format!("処理の指示が {n}/{} 項目しか届きませんでした", job.len()).into());
        }
        let word_pid = session.word.as_ref().map(|w| w.pid); // 後始末で消える前に
        let (excel_pid, printer) = (session.excel.as_ref().map(|e| e.pid), session.printer.clone());
        if done.timed_out {
            // 止める前に、Excel / Word が出していた窓(隠れた確認の窓)を読んでおく
            for (proc, label) in [(&session.word, "Word"), (&session.excel, "Excel")] {
                done.windows.extend(proc.iter().flat_map(|p| window_texts(p.pid)).map(|t| format!("{label} {t}")));
            }
            self.out.log(NAME, crate::log::Level::Error, format!("止まった所: {} 出ていた窓: {}", if done.stage.is_empty() { "(不明)" } else { stage_label(&done.stage) },
                                                                if done.windows.is_empty() { "(見つからず)".into() } else { py_repr(&json!(done.windows)) }));
        }
        if done.timed_out || ended || done.finish.is_none() || done.get("fatal.code") == "JOB_READ_FAILED" {
            // 途中で止まった・応答が無い処理プログラムは使い回さない
            let kept = session.process.stderr.clone();
            self.close(held, done.timed_out, "処理の途中で止まった");
            done.stderr = console_text(&kept.lock().unwrap()).trim().into();
        } else if self.office.keep_alive_sec == 0 {
            self.close(held, false, "使い回さない設定");
        } else {
            self.promise_close();
        }
        done.elapsed_ms = started.elapsed().as_millis() as u64;
        if done.finish == Some(0) && done.stderr.is_empty() {
            self.out.info(NAME, format!("Excel処理終了 mode={mode} {} ms", done.elapsed_ms));
            return Ok(done);
        }
        self.out.warn(NAME, format!("Excel処理結果 mode={mode} finish={} timeout={} 結果={} 指示={} stderr={}",
                                    done.finish.map_or("None".into(), |f| f.to_string()), if done.timed_out { "True" } else { "False" },
                                    py_repr(&J::Object(done.results.clone())), py_repr(&J::Object(job)), head(&done.stderr, 500)));
        // なぜなぜ用: 処理プログラムと Excel が何を返したかを丸ごと残す
        let (code, message) = done.failure(app);
        self.out.event("excel.job", "ng", json!({
            "code": code, "message": message, "detail": joined([done.stuck(), head(&done.stderr, 2000).into()], " / "),
            "app": app, "mode": mode, "finish_code": done.finish, "timed_out": done.timed_out, "stage": stage_label(&done.stage),
            "windows": done.windows, "word_pid": word_pid, "reused_excel": reused, "excel_pid": excel_pid, "printer": printer,
            "elapsed_ms": done.elapsed_ms,
            "results": done.results.iter().filter(|(k, _)| !k.starts_with("png")).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>(),
            "worker_log": done.logs[done.logs.len().saturating_sub(30)..],
        }));
        Ok(done)
    }

    // ---- 使い回しの後始末 ------------------------------------------------

    /// `keep_alive_sec` のあいだ次の処理が無ければ閉じる
    fn promise_close(self: &Arc<Self>) {
        let mine = self.promise.fetch_add(1, Ordering::SeqCst) + 1;
        let me = Arc::downgrade(self);
        let wait = self.office.keep_alive_sec;
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(wait));
            let Some(me) = me.upgrade() else { return };
            // 処理が始まっていれば閉じない(終わった処理がまた約束する)
            let Ok(mut held) = me.session.try_lock() else { return };
            if me.promise.load(Ordering::SeqCst) == mine {
                me.close(&mut held, false, &format!("{wait}秒 使われなかった"));
            }
        });
    }

    /// 使い回している Excel を閉じる(終わるとき)。`limit` のあいだに処理が終わらなければ閉じない
    pub fn shutdown(&self, reason: &str, limit: Duration) {
        let end = Instant::now() + limit;
        loop {
            if let Ok(mut held) = self.session.try_lock() {
                self.promise.fetch_add(1, Ordering::SeqCst);
                return self.close(&mut held, false, reason);
            }
            if Instant::now() >= end {
                return self.out.warn(NAME, "Excel処理が終わらないため、閉じずに終了します");
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// 標準入力を閉じる → VBScript が Excel を終了して抜ける。残れば止める
    fn close(&self, held: &mut Option<Session>, force: bool, reason: &str) {
        let Some(session) = held.take() else { return };
        let p = &session.process;
        p.close_stdin();
        if force {
            p.kill();
        }
        if !p.wait(if force { Duration::from_secs(5) } else { self.grace() + Duration::from_secs(5) }) {
            p.kill();
            p.wait(Duration::from_secs(5));
        }
        if let Some(c) = &session.cscript {
            self.registry.remove(c.pid);
        }
        self.ensure_exit(session.excel.as_ref(), force, Kind::Excel);
        self.ensure_exit(session.word.as_ref(), force, Kind::Word);
        // 標準エラーを読み終えるのを少し待つ(途中で落ちた理由)
        for _ in 0..10 {
            if Arc::strong_count(&p.stderr) == 1 || !p.stderr_text().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.out.info(NAME, format!("Excelを閉じました({reason}・{}件処理)", session.jobs));
        self.out.event("excel.close", "info", json!({"reason": reason, "jobs": session.jobs, "forced": force,
                                                     "excel_pid": session.excel.map(|e| e.pid), "printer": session.printer}));
    }

    fn opened(&self, who: &Identity, kind: Kind) {
        let label = app_label([kind]);
        self.registry.add(who, kind.key());
        self.out.info(NAME, format!("{label}を起動しました pid={}", who.pid));
        self.out.event(&format!("{}.open", kind.key()), "info", json!({format!("{}_pid", kind.key()): who.pid, "printer": (self.printer)()}));
    }

    fn track(&self, hwnd: i64, kind: Kind) -> Option<Identity> {
        let found = (hwnd != 0).then(|| pid_from_hwnd(hwnd)).flatten().and_then(identity);
        match &found {
            Some(who) => self.opened(who, kind),
            None => self.out.warn(NAME, format!("{} の PID を取得できませんでした hwnd={hwnd}", app_label([kind]))),
        }
        found
    }

    /// `WORDPID` の PID。**確かに WINWORD.EXE のときだけ**使う(止めることがあるため)
    fn identify_word(&self, pid: i64) -> Option<Identity> {
        let Some(who) = u32::try_from(pid).ok().filter(|p| *p > 0).and_then(identity) else {
            self.out.warn(NAME, format!("Word の PID を確かめられませんでした pid={pid}"));
            return None;
        };
        if cfg!(windows) && super::words::file_of(&who.exe).to_lowercase() != "winword.exe" {
            self.out.warn(NAME, format!("Word の PID が WINWORD.EXE ではないため使いません pid={pid} exe={}", who.exe));
            return None;
        }
        self.opened(&who, Kind::Word);
        Some(who)
    }

    fn adopt_word(&self, session: &mut Session, word: Option<Identity>) {
        let Some(word) = word else { return };
        let pid = word.pid;
        if let Some(old) = session.word.replace(word).filter(|o| o.pid != pid) {
            self.registry.remove(old.pid); // 前の Word は終わっていた
        }
    }

    /// 利用者がすでに開いていた Word につながった。覚えていれば手放す(後始末でも止めない)
    fn word_shared(&self, session: &mut Session) {
        session.word_shared = true;
        if let Some(word) = session.word.take() {
            self.registry.remove(word.pid);
        }
        self.out.warn(NAME, "Word: 利用者がすでに開いていた Word につながりました。隠さず・終えず・止めません");
        self.out.event("word.shared", "info", json!({"printer": (self.printer)()}));
    }

    /// Word が途中で終わった。残っていれば片付けるのは、こちらが起こした Word だけ
    fn word_lost(&self, session: &mut Session, place: &str) {
        let word = session.word.take();
        let shared = std::mem::take(&mut session.word_shared);
        let place = stage_label(place);
        self.out.warn(NAME, format!("Word が途中で終わりました({}) pid={}", if place.is_empty() { "(不明)" } else { place },
                                    word.as_ref().map_or("-".into(), |w| w.pid.to_string())));
        self.out.event("word.lost", "info", json!({"stage": place, "word_pid": word.as_ref().map(|w| w.pid), "shared": shared}));
        self.ensure_exit(word.as_ref(), false, Kind::Word);
    }

    /// 処理の終わりに Word を終えた / 利用者の文書があるので残した
    fn word_closed(&self, session: &mut Session, quit: bool) {
        let Some(word) = session.word.take() else { return };
        if quit {
            self.ensure_exit(Some(&word), false, Kind::Word);
        } else {
            // 利用者の文書が開いている Word は、こちらのものではなくなった。止めない
            self.registry.remove(word.pid);
            self.out.info(NAME, format!("Word に利用者の文書が開いているため、終えずに残しました pid={}", word.pid));
        }
    }

    /// 確かに終わったかを確かめ、残っていれば**その PID だけ**止める
    fn ensure_exit(&self, who: Option<&Identity>, force: bool, kind: Kind) {
        let Some(who) = who else { return };
        let label = app_label([kind]);
        if !wait_for_exit(who, if force { Duration::ZERO } else { self.grace() }) {
            self.out.warn(NAME, format!("{label}プロセスが終了しないため強制終了します pid={}", who.pid));
            if !terminate_verified(who.pid, who.created, &[if kind == Kind::Word { "winword.exe" } else { "excel.exe" }]) {
                self.out.log(NAME, crate::log::Level::Error, format!("{label}プロセスを終了できませんでした pid={}", who.pid));
                return;
            }
        }
        self.registry.remove(who.pid);
    }
}
