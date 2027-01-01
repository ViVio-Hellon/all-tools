//! 看板の業務(`alltools_biz::kanban`)と、看板の Python とのつなぎ目。
//!
//! 受け持つもの(台帳の 看2・看3): 看板集計・記録の検索・帳票と、盤・手元DB・共有DB とのやり取り・名乗り。
//! 画面の要求は Python が受け、鍵・画面の錠・操作の記録を済ませて、知らせ `ask` の「仕事」(`do`)として頼んでくる。
//! 大設定で Python の処理に戻してあれば頼んでこない。
//!
//! 手元DB は、起動の途中で Python が閉じてから `open` で渡してくる。渡されたあとは、ここだけが書く

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alltools_biz::kanban::desk::Desk;
use alltools_biz::kanban::store::Source;
use alltools_biz::log;
use chrono::Local;
use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::inner::Line;

pub const ID: &str = "kanban";
/// Python に「exe が受け持てる」と伝える環境変数。値は、答えが exe から来たことを確かめる合言葉
pub const ENV: &str = "KANBAN_RUST";
/// 起こし直しのとき、前の代が送り終えるのを待つ上限
const LAST_CLOSE: Duration = Duration::from_secs(30);
/// 終わるとき、残りの記録を Python に渡し終えるのを待つ上限
const LAST_LOGS: Duration = Duration::from_secs(3);

/// 記録を、出た順に Python のログへ渡す列。渡し終えるのを待たない
/// (Python は警告を書くとき「いまの未反映の数」を exe に聞いてくるので、待つと互いに待ち合う)
#[derive(Clone)]
struct Logs(Sender<Entry>);
enum Entry {
    Record(Value),
    /// ここまで渡し終えたら知らせる
    Mark(Sender<()>),
}
impl Logs {
    fn new(line: Line) -> Self {
        let (tx, rx) = channel();
        thread::spawn(move || {
            for entry in rx {
                match entry {
                    Entry::Record(body) => {
                        if let Err(why) = line.ask("/api/inner/record", &body) {
                            line.bridge.shell_log(&format!("看板の記録(Python へ渡せませんでした: {why}): {} {}", body["level"].as_str().unwrap_or(""), body["text"].as_str().unwrap_or("")));
                        }
                    }
                    Entry::Mark(done) => drop(done.send(())),
                }
            }
        });
        Self(tx)
    }
    /// このあいだの記録を、`trace`(画面の要求の記録番号)を付けて渡す
    fn sink(&self, trace: &str) -> log::Local {
        let (tx, trace) = (Mutex::new(self.0.clone()), trace.to_string());
        Arc::new(move |name, level, text| {
            let _ = lock(&tx).send(Entry::Record(json!({"log": name, "level": level.name(), "trace": trace, "text": text})));
        })
    }
    fn flush(&self, limit: Duration) {
        let (tx, rx) = channel();
        if self.0.send(Entry::Mark(tx)).is_ok() {
            let _ = rx.recv_timeout(limit);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Now = Option<(Arc<Desk>, Logs)>;

#[derive(Default)]
pub struct Front {
    now: Mutex<Now>,
    /// 何回目の受け渡しか。開いているあいだに取り消されたら、受け持たない
    turn: AtomicU64,
    /// 前の代が閉じ終わるのを待つためのもの
    last: Mutex<Option<JoinHandle<()>>>,
}

impl Front {
    /// Python からの頼み。知らせを読むスレッドは止めない
    pub fn begin(self: &Arc<Self>, bridge: &Arc<Bridge>, secret: &str, ask: Value) {
        if ask["release"] == true {
            return self.leave();
        }
        let (me, line) = (self.clone(), Line::new(bridge, secret));
        let turn = if ask["do"] == "open" { self.turn.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 };
        thread::spawn(move || {
            let done = catch_unwind(AssertUnwindSafe(|| me.work(&line, turn, &ask))).unwrap_or_else(|_| Err("処理が途中で止まりました".into()));
            let mut answer = match done {
                Ok(value) => json!({"value": value}),
                Err(why) => json!({"error": why}),
            };
            answer["call"] = ask["call"].clone();
            line.send("/api/inner/reply", &answer);
        });
    }

    fn work(&self, line: &Line, turn: u64, ask: &Value) -> Result<Value, String> {
        let (what, given) = (ask["do"].as_str().unwrap_or(""), &ask["given"]);
        match what {
            "stats" | "stats_csv" | "trace" | "trace_item" | "trace_csv" | "reports" | "report" => alltools_biz::kanban::ask(what, given, Local::now().naive_local()),
            "open" => self.open(line, turn, given),
            "close" => {
                self.close(LAST_CLOSE);
                Ok(Value::Null)
            }
            _ => {
                let (desk, logs) = lock(&self.now).clone().ok_or("看板の処理(exe)が始まっていません")?;
                log::with(logs.sink(ask["trace"].as_str().unwrap_or("")), || desk.ask(what, given))
            }
        }
    }

    /// 手元DB を開いて、受け持つ
    fn open(&self, line: &Line, turn: u64, given: &Value) -> Result<Value, String> {
        if let Some(gone) = lock(&self.now).take() {
            *lock(&self.last) = Some(finish(gone));
        }
        let last = lock(&self.last).take();
        if let Some(hand) = last {
            let end = Instant::now() + LAST_CLOSE;
            while !hand.is_finished() && Instant::now() < end {
                thread::sleep(Duration::from_millis(20));
            }
            if !hand.is_finished() {
                return Err("前の看板の処理がまだ終わっていません".into());
            }
        }
        let mut given = given.clone();
        // Store 版の Python が書いた場所は、ほかのプログラムからは違う道に見える
        let there = given["places"].as_array().into_iter().flatten().filter_map(Value::as_str).find(|p| Path::new(p).is_file()).map(String::from);
        given["path"] = there.ok_or("手元DB が見つかりません")?.into();
        let logs = Logs::new(line.clone());
        let desk = log::with(logs.sink(""), || Desk::open(&given, Source::default()))?;
        let mut now = lock(&self.now);
        if self.turn.load(Ordering::SeqCst) != turn {
            return Err("受け渡しは取り消されました".into());
        }
        *now = Some((desk, logs));
        Ok(Value::Null)
    }

    /// 受け持つのをやめる(Python が終わった・受け渡しの取り消し)。残りは送ってから閉じる
    pub fn leave(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        if let Some(gone) = lock(&self.now).take() {
            *lock(&self.last) = Some(finish(gone));
        }
    }

    /// 終わる前に、残りを送って閉じる。Python の標準入力を閉じる**前に**呼ぶ(記録を書けるうちに)
    pub fn close(&self, limit: Duration) {
        let Some((desk, logs)) = lock(&self.now).clone() else {
            return;
        };
        let (hand, end) = (finish((desk, logs.clone())), Instant::now() + limit);
        while !hand.is_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        logs.flush(LAST_LOGS.min(limit));
    }
}

fn finish((desk, logs): (Arc<Desk>, Logs)) -> JoinHandle<()> {
    thread::spawn(move || log::with(logs.sink(""), || desk.close()))
}
