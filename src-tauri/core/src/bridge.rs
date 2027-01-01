//! Python(各ツールの `bridge.py`)を子として起動し、標準入出力で要求を渡す。
//!
//! やりとりの形は各ツールの `bridge.py` の説明と同じ(全ツール共通):
//!
//! ```text
//! 要求  {"id": 7, "method": "POST", "path": "/api/x", "query": "", "headers": [[k, v]], "len": 12}\n<本文>
//! 応答  {"id": 7, "status": 200, "headers": [[k, v]], "len": 345}\n<本文>
//! 知らせ {"event": "started" | "quit" | "fatal" | "remote_stop", ...}\n
//! ```
//!
//! **ポートは使わない。** 画面(WebView)からの要求は、Tauri の独自の宛先で受けて、
//! ここから Python へ渡す。ツールごとに別の Python(別のプロセス・別の import の空間)
//! なので、`app` や `server` のような同じ名前のモジュールを持つツールが並んでも
//! ぶつからない。1つが落ちても、ほかのツールは動き続ける。
//!
//! 作りは資材発注看板システムの `bridge.rs`(立て直し・代の数え方)を、ツールの数だけ
//! 持てるようにしたもの。

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alltools_biz::native::{self, Inside, Said};
use serde_json::{json, Value};

use crate::waiting::{self, Deadline, SharedClock};

/// 標準エラーの末尾を何行覚えておくか(起動に失敗したとき画面に出す)
const STDERR_LINES: usize = 60;

/// 1件の応答を待つ上限。取り込みなどの長い処理は背景で走るので、
/// 1件がこれほど掛かることは無い。止まったまま待たせきりにしないための上限
///
/// **ここの待ちは全部、PC が眠っていたあいだを数えない**(`waiting::Deadline`)。
/// 起動の途中・× で閉じている途中・要求の途中に蓋を閉じても、起きた瞬間に
/// 「起動を終えません」「応答がありません」にしない・Python を孫ごと止めない
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(600);

/// Python が1行目(started / fatal)を言うまで待つ上限。読み込みが詰まって
/// 黙ったままのとき、「起動しています」を出し続けないため
const FIRST_WORD_LIMIT: Duration = Duration::from_secs(180);

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// 起動できなかった理由。画面にそのまま出す
#[derive(Clone, Debug)]
pub struct Failure {
    pub message: String,
    pub hint: String,
    pub log_dir: String,
    /// 連携契約の理由の種類(`config_error` など)。Python が言わなければ空
    pub code: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// まだ Python を起動していない / 起動待ち
    Starting,
    /// 要求を受け付けている
    Started,
    /// 終わった(終了してよいと言われた・落ちた・起動できなかった)
    Ended,
}

/// 子の Python に渡すもの(ツールごと)
#[derive(Clone, Debug)]
pub struct Spec {
    /// ツールの名前(記録用)
    pub id: String,
    /// 一式のフォルダ(`bridge.py` がある所)。Python はここを作業フォルダにして動く
    pub dir: PathBuf,
    /// 合言葉を渡す環境変数(`KANBAN_TOKEN` など)
    pub token_env: String,
    /// 使う Python を指定する環境変数(先にあるものが優先)
    pub python_envs: Vec<String>,
    /// ほかに渡す環境変数
    pub env: Vec<(String, String)>,
    /// 終わるとき・立て直すとき、Python が自分で終わるのを待つ上限
    pub exit_grace: Duration,
    /// exe の名前(見つからないときの案内に出す)
    pub exe_label: String,
}

struct State {
    phase: Phase,
    failure: Option<Failure>,
    /// どの Python で動いているか(画面の診断用)
    python: String,
    /// 何代目の Python か。**立て直したら増える。** 前の代の知らせ(終わった・
    /// 終了してよい)を今の代のものと取り違えないために使う
    generation: u64,
    /// この代の Python を起こし始めたか(開いたタブのツールだけ起こす)
    launched: bool,
    /// 「終了してよい」を言ってから終わったか(落ちたのと区別する)
    said_quit: bool,
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Reply>>>>;
type Hook = Mutex<Option<Box<dyn Fn() + Send + Sync>>>;
type AskHook = Mutex<Option<Box<dyn Fn(Option<Value>) + Send + Sync>>>;

/// いちど動いた Python を、次のツールでは最初に試す(Store 版の代役を何度も試さない)
static PREFERRED: Mutex<Option<(String, Vec<String>)>> = Mutex::new(None);

/// exe の中で動かすツールの作り方。大設定で Python に戻してあれば `None`
pub type Maker = Box<dyn Fn(native::Tell, String) -> Option<Arc<dyn Inside>> + Send + Sync>;

/// exe の中で動いているツールと、後始末が済んだか
struct Within {
    tool: Arc<dyn Inside>,
    closing: Mutex<bool>,
    closed: Arc<(Mutex<bool>, Condvar)>,
}

impl Within {
    /// 後始末を始める(1度だけ。待たない)
    fn begin_close(&self) {
        if std::mem::replace(&mut *self.closing.lock().unwrap(), true) {
            return;
        }
        let (tool, closed) = (self.tool.clone(), self.closed.clone());
        thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tool.close()));
            *closed.0.lock().unwrap() = true;
            closed.1.notify_all();
        });
    }

    fn wait_closed(&self, deadline: &mut Deadline) -> bool {
        waiting::wait_while(&self.closed.1, self.closed.0.lock().unwrap(), deadline, |done| !*done).1
    }
}

type ClosingHook = Mutex<Option<Arc<dyn Fn(Duration) + Send + Sync>>>;

pub struct Bridge {
    spec: Spec,
    token: String,
    state: Mutex<State>,
    changed: Condvar,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Pending,
    next_id: AtomicU64,
    stderr: Arc<Mutex<VecDeque<String>>>,
    on_quit: Hook,
    on_lost: Hook,
    /// 「確認なしで全部を閉じて」(管理者以外停止。入口の Python だけが言う)
    on_remote_stop: Hook,
    /// Python が「受け持ってください」と言った(`Some`)・Python が替わった(`None`)
    on_ask: AskHook,
    on_closing: ClosingHook,
    maker: Mutex<Option<Maker>>,
    within: Mutex<Option<Arc<Within>>>,
    /// 待ちの締め切りを測る時計(試験は止まっていた時間を差し込める時計を渡す)
    clock: SharedClock,
    /// 1行目を待つ上限(`FIRST_WORD_LIMIT`。試験は短くする)
    first_word_limit: Duration,
}

impl Bridge {
    pub fn new(spec: Spec, token: String) -> Arc<Self> {
        Self::with_clock(spec, token, waiting::system_clock(), FIRST_WORD_LIMIT)
    }

    /// 時計と1行目を待つ上限を指定して作る(試験用)
    pub(crate) fn with_clock(spec: Spec, token: String, clock: SharedClock, first_word_limit: Duration) -> Arc<Self> {
        Arc::new(Self {
            spec,
            token,
            state: Mutex::new(State {
                phase: Phase::Starting,
                failure: None,
                python: String::new(),
                generation: 0,
                launched: false,
                said_quit: false,
            }),
            changed: Condvar::new(),
            stdin: Mutex::new(None),
            child: Mutex::new(None),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            stderr: Arc::new(Mutex::new(VecDeque::new())),
            on_quit: Mutex::new(None),
            on_lost: Mutex::new(None),
            on_remote_stop: Mutex::new(None),
            on_ask: Mutex::new(None),
            on_closing: Mutex::new(None),
            maker: Mutex::new(None),
            within: Mutex::new(None),
            clock,
            first_word_limit,
        })
    }

    /// 起きていた時間で数える締め切り
    fn deadline(&self, limit: Duration) -> Deadline {
        Deadline::new(limit, self.clock.clone())
    }

    pub fn exit_grace(&self) -> Duration {
        self.spec.exit_grace
    }

    /// exe の中で動かすときの作り方
    pub fn set_maker(&self, maker: Maker) {
        *self.maker.lock().unwrap() = Some(maker);
    }

    fn within(&self) -> Option<Arc<Within>> {
        self.within.lock().unwrap().clone()
    }

    /// exe の中で動かす。Python に任せるなら `false`
    fn start_within(self: &Arc<Self>) -> bool {
        let generation = self.state.lock().unwrap().generation;
        let weak = Arc::downgrade(self);
        let tell: native::Tell = Arc::new(move |said| {
            let Some(me) = weak.upgrade().filter(|me| me.is_current(generation)) else { return };
            match said {
                Said::RemoteStop => me.on_event("remote_stop", &Value::Null),
                Said::Quit => {
                    me.on_event("quit", &Value::Null);
                    // Python なら、ここで自分で終わっていく
                    thread::spawn(move || {
                        let Some(within) = me.within() else { return };
                        within.begin_close();
                        within.wait_closed(&mut me.deadline(Duration::MAX));
                        if me.is_current(generation) {
                            me.set_phase(Phase::Ended, None);
                        }
                    });
                }
            }
        });
        let made = self.maker.lock().unwrap().as_ref().and_then(|make| make(tell, self.token.clone()));
        let Some(tool) = made else { return false };
        *self.within.lock().unwrap() = Some(Arc::new(Within { tool: tool.clone(), closing: Mutex::new(false), closed: Arc::default() }));
        self.state.lock().unwrap().python = "日報複合ツールの exe の中(Rust)".into();
        match tool.start() {
            Ok(()) => self.set_phase(Phase::Started, None),
            Err(f) => {
                self.within.lock().unwrap().take();
                self.shell_log(&format!("起動できない: {} / {}", f.message, f.hint.replace('\n', " ")));
                self.set_phase(Phase::Ended, Some(Failure { message: f.message, hint: f.hint, log_dir: f.log_dir, code: String::new() }));
            }
        }
        true
    }

    /// 「終了してよい」と言われたときに呼ぶもの
    pub fn set_on_quit(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_quit.lock().unwrap() = Some(Box::new(f));
    }

    /// 「確認なしで全部を閉じて」(`remote_stop`。管理者以外停止)と言われたときに呼ぶもの
    pub fn set_on_remote_stop(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_remote_stop.lock().unwrap() = Some(Box::new(f));
    }

    /// 業務の一部を exe が受け持つツールの、始まりの知らせ(`calendar.rs` など)。**別のスレッドで動かすのは呼ばれた側**
    pub fn set_on_ask(&self, f: impl Fn(Option<Value>) + Send + Sync + 'static) {
        *self.on_ask.lock().unwrap() = Some(Box::new(f));
    }

    /// Python の標準入力を閉じる**前に**呼ぶもの(待ってよい上限を渡す)
    pub fn set_on_closing(&self, f: impl Fn(Duration) + Send + Sync + 'static) {
        *self.on_closing.lock().unwrap() = Some(Arc::new(f));
    }

    /// 後始末を頼んでから、標準入力を閉じる(= もう要求は来ない)
    fn close_stdin(&self, limit: Duration) {
        let closing = self.on_closing.lock().unwrap().clone();
        if let Some(f) = closing {
            f(limit);
        }
        self.stdin.lock().unwrap().take();
    }

    pub fn shell_log(&self, text: &str) {
        crate::places::shell_log_for(&self.spec, text);
    }

    fn asked(&self, given: Option<Value>) {
        if let Some(f) = self.on_ask.lock().unwrap().as_ref() {
            f(given);
        }
    }

    /// 受け付けていた Python が、言われもせずに居なくなったときに呼ぶもの
    /// (そのツールの画面を読み直して、理由の画面を出す)
    pub fn set_on_lost(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_lost.lock().unwrap() = Some(Box::new(f));
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase.clone()
    }

    pub fn failure(&self) -> Option<Failure> {
        self.state.lock().unwrap().failure.clone()
    }

    pub fn python(&self) -> String {
        self.state.lock().unwrap().python.clone()
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lock().unwrap().iter().cloned().collect()
    }

    /// 起こし始めたか(まだならこのツールの Python は居ない)
    pub fn launched(&self) -> bool {
        self.state.lock().unwrap().launched
    }

    /// 「終了してよい」を言って終わったか(落ちた・起動できなかったのではない)
    pub fn ended_by_quit(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.phase == Phase::Ended && state.said_quit && state.failure.is_none()
    }

    /// まだなら、別のスレッドで起こす(**開いたタブのツールだけ**起こす)。
    /// 起こし始めたのがこの呼び出しなら `true`
    pub fn ensure_started(self: &Arc<Self>) -> bool {
        {
            let mut state = self.state.lock().unwrap();
            if state.launched {
                return false;
            }
            state.launched = true;
        }
        let me = self.clone();
        let _ = thread::Builder::new().name(format!("start-{}", self.spec.id)).spawn(move || me.start());
        true
    }

    /// 受け付けが始まるか、終わるまで待つ。始まっていれば `true`
    pub fn wait_started(&self, limit: Duration) -> bool {
        let mut deadline = self.deadline(limit);
        let (state, _) = waiting::wait_while(&self.changed, self.state.lock().unwrap(), &mut deadline, |s| s.phase == Phase::Starting);
        state.phase == Phase::Started
    }

    /// 終わるまで待つ(終了の知らせを待つとき)。終わっていれば `true`
    #[allow(dead_code)]
    pub fn wait_ended(&self, limit: Duration) -> bool {
        let mut deadline = self.deadline(limit);
        waiting::wait_while(&self.changed, self.state.lock().unwrap(), &mut deadline, |s| s.phase != Phase::Ended).1
    }

    /// 「終了してよい」が届くか、終わるまで待つ(終わり方の途中で)。届いていれば `true`
    pub fn wait_quit(&self, limit: Duration) -> bool {
        let mut deadline = self.deadline(limit);
        waiting::wait_while(&self.changed, self.state.lock().unwrap(), &mut deadline, |s| {
            !s.said_quit && s.phase != Phase::Ended
        })
        .1
    }

    fn set_phase(&self, phase: Phase, failure: Option<Failure>) {
        let mut state = self.state.lock().unwrap();
        // 一度失敗の理由が入ったら、あとの「終わった」で消さない
        if failure.is_some() {
            state.failure = failure;
        }
        state.phase = phase;
        self.changed.notify_all();
    }

    fn fail(&self, message: String, hint: String) {
        crate::places::shell_log_for(&self.spec, &format!("{message} / {}", hint.replace('\n', " ")));
        self.set_phase(Phase::Ended, Some(Failure { message, hint, log_dir: String::new(), code: String::new() }));
    }

    /// Python を探して起動する。**見つかるまで候補を順に試す。**
    ///
    /// Windows には「Python が入っていないのに `python.exe` がある」状態がある
    /// (Microsoft Store へ案内するだけの代役)。それは何も話さずにすぐ終わるので、
    /// 1行も返さずに終わった候補は「使えない」として次へ進む。
    pub fn start(self: &Arc<Self>) {
        {
            let mut state = self.state.lock().unwrap();
            state.launched = true;
            state.said_quit = false;
        }
        if self.start_within() {
            return;
        }
        let script = self.spec.dir.join("bridge.py");
        if !script.is_file() {
            self.fail(
                format!("bridge.py が見つかりません: {}", script.display()),
                format!(
                    "{} は、日報複合ツール一式が入ったフォルダ(config/tools.json がある所)の直下に置いてください\
                     (ショートカットを作るのは大丈夫です)。",
                    self.spec.exe_label
                ),
            );
            return;
        }
        let mut tried = Vec::new();
        for (program, args) in self.python_candidates() {
            tried.push(program.clone());
            if self.spawn(&program, &args, &script).is_err() {
                continue; // 見つからない
            }
            // 1行目(started / fatal)か、何も言わずに終わるのを待つ。**起動の途中で蓋を
            // 閉じても、眠っていたあいだは数えない**(起きた直後に Python を止めない)
            let mut deadline = self.deadline(self.first_word_limit);
            let (state, _) = waiting::wait_while(&self.changed, self.state.lock().unwrap(), &mut deadline, |s| s.phase == Phase::Starting);
            if state.phase == Phase::Starting {
                drop(state);
                self.kill_child();
                self.fail(
                    "Python が起動を終えません".into(),
                    format!("{} 秒待っても「受け付けを始めた」が届きませんでした。もう一度開いてください。", self.first_word_limit.as_secs()),
                );
                return;
            }
            let spoke = state.phase == Phase::Started || state.failure.is_some();
            drop(state);
            if spoke {
                if self.phase() == Phase::Started {
                    *PREFERRED.lock().unwrap() = Some((program.clone(), args.clone()));
                } else if let Some(f) = self.failure() {
                    crate::places::shell_log_for(&self.spec, &format!("起動できない: {} / {}", f.message, f.hint.replace('\n', " ")));
                }
                return;
            }
            // 何も言わずに終わった。次の候補へ
            let mut state = self.state.lock().unwrap();
            state.phase = Phase::Starting;
        }
        self.fail(
            "Python が見つかりません(または起動できません)".into(),
            format!(
                "https://www.python.org/downloads/ から Python 3.9 以上を入れてください。\
                 インストーラの最初の画面で「Add python.exe to PATH」に必ずチェックを入れます。\n\
                 入れたあと、コマンドプロンプトでこのフォルダへ移り、次を1度だけ実行してください:\n\
                 python -m pip install -r requirements.txt\n\n試したもの: {}",
                tried.join(" / ")
            ),
        );
    }

    /// 試す Python の順番。指定(`<ツール>_PYTHON` → `ALLTOOLS_PYTHON`)があればそれだけ。
    fn python_candidates(&self) -> Vec<(String, Vec<String>)> {
        python_candidates(&self.spec.python_envs)
    }

    fn spawn(self: &Arc<Self>, program: &str, args: &[String], script: &Path) -> std::io::Result<()> {
        let mut command = Command::new(program);
        // **`-X utf8`(UTF-8 モード)にしない。** 各ツールは単体のとき Windows の既定の
        // 文字コードで動いていた。UTF-8 モードにすると、tasklist などの日本語の出力
        // (Shift-JIS)を UTF-8 で読もうとして落ち、ツールが起動できなかった。
        // やりとり(標準入出力)だけを UTF-8 にする(PYTHONIOENCODING)
        command
            .args(args)
            .arg(script)
            .current_dir(&self.spec.dir)
            .env(&self.spec.token_env, &self.token)
            .env("PYTHONIOENCODING", "utf-8")
            .env_remove("PYTHONUTF8")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.spec.env {
            command.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // コンソールの窓を出さない
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        *self.stdin.lock().unwrap() = child.stdin.take();
        *self.child.lock().unwrap() = Some(child);
        self.state.lock().unwrap().python = std::iter::once(program.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");

        // 標準エラー: 末尾だけ覚える(Python のログもここに出る)
        let tail = self.stderr.clone();
        thread::Builder::new()
            .name(format!("stderr-{}", self.spec.id))
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut tail = tail.lock().unwrap();
                    if tail.len() >= STDERR_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            })?;

        // 標準出力: 応答と知らせを読む
        let me = self.clone();
        let generation = self.state.lock().unwrap().generation;
        thread::Builder::new()
            .name(format!("stdout-{}", self.spec.id))
            .spawn(move || me.read_loop(stdout, generation))?;
        Ok(())
    }

    fn read_loop(self: Arc<Self>, stdout: impl Read, generation: u64) {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut was_started = false;
        let mut said_quit = false;
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let head: Value = match serde_json::from_str(line.trim_end()) {
                Ok(v) => v,
                Err(_) => continue, // 形の崩れた行は飛ばす(本来は来ない)
            };
            let len = head.get("len").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut body = vec![0u8; len];
            if len > 0 && reader.read_exact(&mut body).is_err() {
                break;
            }
            if let Some(event) = head.get("event").and_then(Value::as_str) {
                was_started |= event == "started";
                said_quit |= event == "quit";
                if self.is_current(generation) {
                    self.on_event(event, &head);
                }
                continue;
            }
            let id = head.get("id").and_then(Value::as_u64).unwrap_or(0);
            let reply = Reply {
                status: head.get("status").and_then(Value::as_u64).unwrap_or(500) as u16,
                headers: head
                    .get("headers")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|pair| {
                                let pair = pair.as_array()?;
                                Some((pair.first()?.as_str()?.to_string(), pair.get(1)?.as_str()?.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                body,
            };
            if let Some(sender) = self.pending.lock().unwrap().remove(&id) {
                let _ = sender.send(reply);
            }
        }
        // 立て直しで終わった前の代なら、何もしない(今の代はもう動き始めている)
        if !self.is_current(generation) {
            return;
        }
        // 終わった。待っている要求には「答えられない」を返す(送り手を捨てる)
        self.pending.lock().unwrap().clear();
        self.set_phase(Phase::Ended, None);
        self.asked(None);
        if was_started && !said_quit {
            let tail = self.stderr_tail();
            let last: Vec<_> = tail.iter().rev().take(8).rev().cloned().collect();
            crate::places::shell_log_for(&self.spec, &format!("知らせずに終わった。最後の出力: {}", last.join(" | ")));
            if let Some(f) = self.on_lost.lock().unwrap().as_ref() {
                f();
            }
        }
    }

    fn on_event(&self, event: &str, head: &Value) {
        match event {
            "started" => {
                self.asked(None);
                self.set_phase(Phase::Started, None);
            }
            "ask" => self.asked(Some(head.clone())),
            "fatal" => {
                let text = |key: &str| head.get(key).and_then(Value::as_str).unwrap_or("").to_string();
                self.set_phase(
                    Phase::Ended,
                    Some(Failure { message: text("message"), hint: text("hint"), log_dir: text("log_dir"), code: text("code") }),
                );
            }
            "quit" => {
                {
                    let mut state = self.state.lock().unwrap();
                    state.said_quit = true;
                    self.changed.notify_all();
                }
                if let Some(f) = self.on_quit.lock().unwrap().as_ref() {
                    f();
                }
            }
            "remote_stop" => {
                if let Some(f) = self.on_remote_stop.lock().unwrap().as_ref() {
                    f();
                }
            }
            _ => {}
        }
    }

    /// 要求を1件渡して、応答を待つ。
    pub fn call(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Result<Reply, String> {
        self.call_with(method, path, query, headers, body, REPLY_TIMEOUT)
    }

    /// 要求を1件渡して、応答を待つ(待つ上限を指定する)。
    pub fn call_with(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: Vec<(String, String)>,
        body: &[u8],
        limit: Duration,
    ) -> Result<Reply, String> {
        let mut headers = headers;
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-tool-token"));
        headers.push(("X-Tool-Token".into(), self.token.clone()));
        self.forward(method, path, query, headers, body, limit)
    }

    /// その合言葉は、このツールの画面に渡したものか(ブラウザ版の、外枠が自分で答える口)
    pub fn token_is(&self, given: &str) -> bool {
        !self.token.is_empty() && given.len() == self.token.len() && given.bytes().zip(self.token.bytes()).fold(0, |a, (x, y)| a | (x ^ y)) == 0
    }

    /// 要求を1件、**ヘッダーを足さずに**渡す。ブラウザ版の画面からの要求はこれで渡す ──
    /// 127.0.0.1 へはほかのプログラムも来られるので、合言葉を足すと誰の要求でも通ってしまう
    pub fn forward(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: Vec<(String, String)>,
        body: &[u8],
        limit: Duration,
    ) -> Result<Reply, String> {
        if self.phase() != Phase::Started {
            return Err("Python が動いていません".into());
        }
        if let Some(within) = self.within() {
            let made = within.tool.answer(&alltools_biz::http::Ask::new(method, path, query, headers, body));
            return Ok(Reply { status: made.status, headers: made.headers, body: made.body });
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let head = json!({
            "id": id,
            "method": method,
            "path": path,
            "query": query,
            "headers": headers.iter().map(|(k, v)| vec![k.clone(), v.clone()]).collect::<Vec<_>>(),
            "len": body.len(),
        });
        let (sender, receiver) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, sender);
        {
            let mut stdin = self.stdin.lock().unwrap();
            let Some(pipe) = stdin.as_mut() else {
                self.pending.lock().unwrap().remove(&id);
                return Err("Python への通り道が閉じています".into());
            };
            let mut frame = serde_json::to_vec(&head).map_err(|e| e.to_string())?;
            frame.push(b'\n');
            frame.extend_from_slice(body);
            if let Err(e) = pipe.write_all(&frame).and_then(|_| pipe.flush()) {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("Python へ渡せませんでした: {e}"));
            }
        }
        // 1回の長い待ちにしない(短い待ちの繰り返しで、眠っていたあいだを数えない)
        waiting::recv_until(&receiver, &mut self.deadline(limit)).map_err(|_| {
            self.pending.lock().unwrap().remove(&id);
            "Python から応答がありません".to_string()
        })
    }

    /// JSON を送って JSON で受け取る(外枠が自分で Python に訊くとき)。Origin は付けない
    pub fn call_json(&self, method: &str, path: &str, body: &Value, limit: Duration) -> Result<(u16, Value), String> {
        let data = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let reply = self.call_with(
            method,
            path,
            "",
            vec![
                ("Host".into(), "app.localhost".into()),
                ("Content-Type".into(), "application/json".into()),
                ("Accept".into(), "application/json".into()),
            ],
            &data,
            limit,
        )?;
        let value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        Ok((reply.status, value))
    }

    fn is_current(&self, generation: u64) -> bool {
        self.state.lock().unwrap().generation == generation
    }

    /// **Python だけを立て直す**(窓は閉じない)。看板のモード切替・「もう一度開く」で使う。
    ///
    /// 前半(`mark_restarting`)と後半(`finish_restart`)に分けてある。
    /// 前半(すぐ終わる): 「起動しています」にして、前の代の知らせを無視し始める。
    /// これを先に済ませれば、直後に読み直した画面は前の代へ行かない
    pub fn mark_restarting(&self) {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        state.phase = Phase::Starting;
        state.failure = None;
        state.said_quit = false;
        state.launched = true;
        self.changed.notify_all();
    }

    /// 立て直しの後半(時間がかかる): 前の代が書き戻しを済ませて終わるのを待ち、次を起こす
    pub fn finish_restart(self: &Arc<Self>) {
        self.close_and_wait(self.spec.exit_grace);
        self.pending.lock().unwrap().clear();
        self.stderr.lock().unwrap().clear();
        self.start();
    }

    /// 終える。標準入力を閉じて Python に終わってもらい、終わらなければ止める。
    pub fn shutdown(&self, grace: Duration) {
        self.close_and_wait(grace);
        let mut state = self.state.lock().unwrap();
        if state.phase != Phase::Ended && state.launched {
            state.phase = Phase::Ended;
            self.changed.notify_all();
        }
    }

    /// 標準入力を閉じて、**自分で終わるのを待つだけ**(止めない)。終わっていれば `true`。
    /// ふつうの `--stop` で使う(書き戻しの途中でも、最後まで済ませてもらう)
    pub fn close_gently(&self, limit: Duration) -> bool {
        if let Some(within) = self.within() {
            within.begin_close();
            return within.wait_closed(&mut self.deadline(limit));
        }
        self.close_stdin(limit);
        let mut deadline = self.deadline(limit);
        loop {
            match self.child.lock().unwrap().as_mut().map(|c| c.try_wait()) {
                None | Some(Ok(Some(_))) => return true,
                _ => {}
            }
            if deadline.passed() {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn close_and_wait(&self, grace: Duration) {
        if let Some(within) = self.within() {
            within.begin_close();
            within.wait_closed(&mut self.deadline(grace));
            self.within.lock().unwrap().take();
            return;
        }
        self.close_stdin(grace);
        let mut child = self.child.lock().unwrap();
        if let Some(child) = child.as_mut() {
            // 書き戻しを済ませて自分で終わるのを待つ。**× で閉じている途中に蓋を閉じても、
            // 眠っていたあいだは数えない**(起きた直後に孫ごと止めると、最後の書き戻しが切れる)
            let mut deadline = self.deadline(grace);
            while !deadline.passed() {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if !matches!(child.try_wait(), Ok(Some(_))) {
                kill_tree(child);
            }
            let _ = child.wait();
        }
        child.take();
    }

    fn kill_child(&self) {
        self.stdin.lock().unwrap().take();
        if let Some(mut child) = self.child.lock().unwrap().take() {
            kill_tree(&mut child);
            let _ = child.wait();
        }
    }
}

/// 子を**孫ごと**止める。Windows の `python.exe` は、ストア版の別名・`py.exe`・venv の
/// 振り分け役のように、本物の Python を子として起こすだけのことがある。`kill()` は
/// その振り分け役しか止めないので、本物の Python が残ってフォルダを掴み続けた
/// (現場: stop.bat のあとも all-tools フォルダを消せず、タスクマネージャーで Python を切った)。
/// Windows では `taskkill /T` で子ごと止め、念のため `kill()` も呼ぶ。
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = child.kill();
}

/// 試す Python の順番。環境変数(`names` の順)で決めてあれば、それだけ
pub fn python_candidates(names: &[String]) -> Vec<(String, Vec<String>)> {
    for name in names {
        if let Ok(path) = std::env::var(name) {
            if !path.trim().is_empty() {
                return vec![(path.trim().to_string(), vec![])];
            }
        }
    }
    let mut list = default_pythons();
    if let Some(found) = PREFERRED.lock().unwrap().clone() {
        list.retain(|c| *c != found);
        list.insert(0, found);
    }
    list
}

fn default_pythons() -> Vec<(String, Vec<String>)> {
    if cfg!(windows) {
        // python.exe → py ランチャ(PATH に入れ忘れても py は入っていることが多い)
        vec![("python.exe".into(), vec![]), ("py.exe".into(), vec!["-3".into()])]
    } else {
        vec![("python3".into(), vec![]), ("python".into(), vec![])]
    }
}

/// 起動ごとの合言葉。ほかのプロセスから Python へ要求は届かないが
/// (標準入出力は親子だけのもの)、アプリ側の確認はそのまま生かす。
pub fn new_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut text = String::new();
    for i in 0..4u32 {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_u32(std::process::id());
        h.write_u32(i);
        text.push_str(&format!("{:016x}", h.finish()));
    }
    text
}

/// ほかの組み立て(`closing.rs` など)の試験から使う、外枠から見た Python の代わり
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// `bridge.py` と同じやりとりをする小さな台本で動く `Bridge`(起こすのは呼んだ側)。
    /// 一時フォルダは呼んだ側が消す
    pub fn fake(name: &str, id: &str) -> (Arc<Bridge>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("alltools_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bridge.py"), tests::FAKE_BRIDGE).unwrap();
        (Bridge::new(tests::spec(&dir, id), "x".into()), dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn 合言葉は毎回違い十分に長い() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    /// 外枠から見た Python の代わり(`bridge.py` と同じやりとりをする小さな台本)
    pub(super) const FAKE_BRIDGE: &str = r#"
import json, os, sys, time
out = sys.stdout.buffer
def gate(name):
    # 試験が置く札(ファイル)が現れるまで待つ(起動に手間取る・書き戻しに手間取る、のまね)
    path = os.environ.get(name)
    while path and not os.path.exists(path):
        time.sleep(0.02)
if os.environ.get("FAKE_FATAL"):
    out.write(json.dumps({"event": "fatal", "message": "ブラウザ版が動いています", "hint": "閉じてから"}).encode() + b"\n"); out.flush()
    sys.exit(1)
gate("FAKE_START_GATE")
out.write(b'{"event": "started"}\n'); out.flush()
inp = sys.stdin.buffer
while True:
    line = inp.readline()
    if not line:
        # 標準入力が閉じた = 終わってよい。最後の書き戻しを済ませてから終わる
        gate("FAKE_EXIT_GATE")
        if os.environ.get("FAKE_EXIT_MARK"):
            open(os.environ["FAKE_EXIT_MARK"], "w").close()
        break
    head = json.loads(line)
    n = head.get("len", 0)
    body = inp.read(n) if n else b""
    if head["path"] == "/api/slow":
        gate("FAKE_SLOW_GATE")
    if head["path"] == "/api/say-remote-stop":
        # 入口の管理者以外停止のまね: 答えてから「確認なしで全部を閉じて」と言う
        out.write(json.dumps({"id": head["id"], "status": 200, "headers": [], "len": 2}).encode() + b"\n{}")
        out.write(b'{"event": "remote_stop"}\n'); out.flush()
        continue
    if head["path"] == "/api/shutdown":
        out.write(json.dumps({"id": head["id"], "status": 200, "headers": [], "len": 2}).encode() + b"\n{}")
        out.write(b'{"event": "quit"}\n'); out.flush()
        continue
    token = dict((k.lower(), v) for k, v in head["headers"]).get("x-tool-token", "")
    data = json.dumps({"pid": os.getpid(), "path": head["path"], "body": body.decode(),
                       "token": token, "shell": os.environ.get("ALLTOOLS_SHELL", "")}).encode()
    out.write(json.dumps({"id": head["id"], "status": 200, "headers": [["X-Ok", "1"]],
                          "len": len(data)}).encode() + b"\n" + data)
    out.flush()
"#;

    pub(super) fn spec(dir: &Path, id: &str) -> Spec {
        let python = if cfg!(windows) { "python.exe" } else { "python3" };
        std::env::set_var(format!("{}_PYTHON", id.to_uppercase()), python);
        Spec {
            id: id.into(),
            dir: dir.to_path_buf(),
            token_env: format!("{}_TOKEN", id.to_uppercase()),
            python_envs: vec![format!("{}_PYTHON", id.to_uppercase())],
            env: vec![("ALLTOOLS_SHELL".into(), "1".into())],
            exit_grace: Duration::from_secs(5),
            exe_label: "AllTools.exe".into(),
        }
    }

    fn pid_of(reply: &Reply) -> u64 {
        let v: Value = serde_json::from_slice(&reply.body).unwrap();
        v["pid"].as_u64().unwrap()
    }

    #[test]
    fn 起こして渡して_立て直しても前の代の終わりを取り違えない() {
        let dir = std::env::temp_dir().join(format!("alltools_bridge_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bridge.py"), FAKE_BRIDGE).unwrap();

        let bridge = Bridge::new(spec(&dir, "faketool"), "合言葉".into());
        assert!(!bridge.launched(), "開くまでは起こさない");
        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        bridge.set_on_lost(move || flag.store(true, Ordering::SeqCst));
        assert!(bridge.ensure_started());
        assert!(!bridge.ensure_started(), "2度は起こさない");
        assert!(bridge.wait_started(Duration::from_secs(30)), "{:?}", bridge.stderr_tail());

        let first = bridge.call("POST", "/api/mode", "", vec![], "{\"mode\":\"warehouse\"}".as_bytes()).unwrap();
        assert_eq!(first.status, 200);
        assert_eq!(first.header("x-ok"), Some("1"));
        let v: Value = serde_json::from_slice(&first.body).unwrap();
        assert_eq!(v["path"], "/api/mode");
        assert_eq!(v["body"], "{\"mode\":\"warehouse\"}");
        assert_eq!(v["token"], "合言葉", "外枠が合言葉を付ける");
        assert_eq!(v["shell"], "1", "日報複合ツールの中で動いていることを渡す");

        bridge.mark_restarting();
        bridge.finish_restart();
        assert_eq!(bridge.phase(), Phase::Started);
        let second = bridge.call("GET", "/", "", vec![], b"").unwrap();
        assert_ne!(pid_of(&first), pid_of(&second), "新しい Python が答える");
        thread::sleep(Duration::from_millis(300));
        assert!(!lost.load(Ordering::SeqCst), "立て直しで終わった前の代を「落ちた」と読まない");

        // 「終了してよい」を言って終わったのは、落ちたのとは別
        let quit = Arc::new(AtomicBool::new(false));
        let flag = quit.clone();
        bridge.set_on_quit(move || flag.store(true, Ordering::SeqCst));
        let reply = bridge.call("POST", "/api/shutdown", "", vec![], b"{}").unwrap();
        assert_eq!(reply.status, 200);
        bridge.shutdown(Duration::from_secs(5));
        assert!(bridge.wait_ended(Duration::from_secs(5)));
        assert!(quit.load(Ordering::SeqCst));
        assert!(bridge.ended_by_quit());
        assert!(!lost.load(Ordering::SeqCst));
        assert!(bridge.call("GET", "/", "", vec![], b"").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 管理者以外停止の知らせで確認なしに閉じる口を呼び_終了してよいとは取り違えない() {
        let (bridge, dir) = testing::fake("remote_stop", "fakeportal");
        let asked = Arc::new(AtomicBool::new(false));
        let flag = asked.clone();
        bridge.set_on_remote_stop(move || flag.store(true, Ordering::SeqCst));
        let quit = Arc::new(AtomicBool::new(false));
        let quit_flag = quit.clone();
        bridge.set_on_quit(move || quit_flag.store(true, Ordering::SeqCst));
        assert!(bridge.ensure_started());
        assert!(bridge.wait_started(Duration::from_secs(30)), "{:?}", bridge.stderr_tail());
        assert_eq!(bridge.call("POST", "/api/say-remote-stop", "", vec![], b"{}").unwrap().status, 200);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !asked.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(asked.load(Ordering::SeqCst), "入口の「確認なしで閉じて」が届かない");
        assert!(!quit.load(Ordering::SeqCst), "「終了してよい」(確認を出す終わり方)と取り違えた");
        assert_eq!(bridge.phase(), Phase::Started, "入口はまだ動いている(外枠が閉じる)");
        bridge.shutdown(Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 眠っても数えない待ちの試験の土台: 止まっていた時間を差し込める時計と、札(ファイル)の置き場
    struct Sleepy {
        dir: PathBuf,
        clock: Arc<crate::waiting::testing::FakeClock>,
    }

    impl Sleepy {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("alltools_sleepy_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("bridge.py"), FAKE_BRIDGE).unwrap();
            Self { dir, clock: crate::waiting::testing::FakeClock::new() }
        }

        fn bridge(&self, id: &str, env: &[(&str, &str)], first_word: Duration) -> Arc<Bridge> {
            let mut s = spec(&self.dir, id);
            for (k, v) in env {
                s.env.push((k.to_string(), self.dir.join(v).display().to_string()));
            }
            s.exit_grace = Duration::from_secs(3);
            Bridge::with_clock(s, "x".into(), self.clock.clone(), first_word)
        }

        fn put(&self, name: &str) {
            std::fs::write(self.dir.join(name), b"").unwrap();
        }

        fn has(&self, name: &str) -> bool {
            self.dir.join(name).exists()
        }

        /// 待っている側が時計を見ているのを確かめてから蓋を閉じ、起きたことに気づくまで待つ
        fn sleep_while_waiting(&self) {
            self.clock.wait_looked(2);
            self.clock.sleep(Duration::from_secs(3600));
            self.clock.wait_looked(2);
        }
    }

    impl Drop for Sleepy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn 起動の途中で眠っても_起きてから受け付けが始まれば動く() {
        let t = Sleepy::new("start");
        let bridge = t.bridge("sleepstart", &[("FAKE_START_GATE", "go")], Duration::from_secs(3));
        let me = bridge.clone();
        let starting = thread::spawn(move || me.start());
        t.sleep_while_waiting();
        assert_eq!(bridge.phase(), Phase::Starting, "起きた直後に「Python が起動を終えません」にした: {:?}", bridge.failure());
        t.put("go");
        starting.join().unwrap();
        assert_eq!(bridge.phase(), Phase::Started, "{:?}", bridge.failure());
        // 受け付けの開始を待つ側(画面の要求)も同じ
        assert!(bridge.wait_started(Duration::from_secs(1)));
        bridge.shutdown(Duration::from_secs(5));
    }

    #[test]
    fn 起動を待つのはふつうは上限まで() {
        let t = Sleepy::new("startlimit");
        let bridge = t.bridge("sleeplimit", &[("FAKE_START_GATE", "never")], Duration::from_millis(600));
        bridge.start();
        assert_eq!(bridge.phase(), Phase::Ended);
        assert_eq!(bridge.failure().map(|f| f.message).as_deref(), Some("Python が起動を終えません"));
    }

    #[test]
    fn 閉じている途中で眠っても_書き戻しを済ませるまで止めない() {
        let t = Sleepy::new("close");
        let bridge = t.bridge("sleepclose", &[("FAKE_EXIT_GATE", "written"), ("FAKE_EXIT_MARK", "finished")], FIRST_WORD_LIMIT);
        bridge.start();
        assert_eq!(bridge.phase(), Phase::Started, "{:?}", bridge.stderr_tail());
        let me = bridge.clone();
        let closing = thread::spawn(move || me.shutdown(me.exit_grace()));
        t.sleep_while_waiting();
        t.put("written"); // 最後の書き戻しが済んだ
        closing.join().unwrap();
        assert!(t.has("finished"), "起きた直後に Python を孫ごと止めた(最後の書き戻しが切れる)");
    }

    #[test]
    fn 閉じるのを待つのはふつうは上限まで() {
        let t = Sleepy::new("closelimit");
        let bridge = t.bridge("sleepcloselimit", &[("FAKE_EXIT_GATE", "never"), ("FAKE_EXIT_MARK", "finished")], FIRST_WORD_LIMIT);
        bridge.start();
        let started = Instant::now();
        bridge.shutdown(Duration::from_millis(600));
        assert!(started.elapsed() < Duration::from_secs(20), "上限で止めない");
        assert!(!t.has("finished"), "上限を過ぎたら止める");
    }

    #[test]
    fn 要求の途中で眠っても_起きてから届いた応答を返す() {
        let t = Sleepy::new("call");
        let bridge = t.bridge("sleepcall", &[("FAKE_SLOW_GATE", "answered")], FIRST_WORD_LIMIT);
        bridge.start();
        let me = bridge.clone();
        let calling = thread::spawn(move || me.call_with("GET", "/api/slow", "", vec![], b"", Duration::from_secs(3)));
        t.sleep_while_waiting();
        t.put("answered");
        let reply = calling.join().unwrap();
        assert_eq!(reply.map(|r| r.status), Ok(200), "起きた直後に「応答がありません」にした");
        bridge.shutdown(Duration::from_secs(5));
    }

    #[test]
    fn 起動できない理由はpythonが言ったとおりに出す() {
        let dir = std::env::temp_dir().join(format!("alltools_bridge_fatal_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bridge.py"), FAKE_BRIDGE).unwrap();
        let mut s = spec(&dir, "fataltool");
        s.env.push(("FAKE_FATAL".into(), "1".into()));
        let bridge = Bridge::new(s, "x".into());
        bridge.start();
        assert_eq!(bridge.phase(), Phase::Ended);
        let failure = bridge.failure().expect("理由がある");
        assert_eq!(failure.message, "ブラウザ版が動いています");
        assert!(!bridge.ended_by_quit());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bridge_pyが無ければ置き場所を案内する() {
        let dir = std::env::temp_dir().join(format!("alltools_bridge_none_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bridge = Bridge::new(spec(&dir, "nonetool"), "x".into());
        bridge.start();
        let failure = bridge.failure().unwrap();
        assert!(failure.message.contains("bridge.py"));
        assert!(failure.hint.contains("AllTools.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
