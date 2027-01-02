//! 各ツールを exe の中で動かし、画面の要求を渡す。
//!
//! **ポートは使わない。** 画面(WebView)からの要求は、Tauri の独自の宛先で受けて、ここからツールへ渡す。
//! 1つが起動できなくても、ほかのツールは動き続ける。「もう一度開く」で、そのツールだけを起こし直せる
//! (代の数え方で、前の代の知らせを今の代のものと取り違えない)。

use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alltools_biz::native::{self, Inside, Said};
use serde_json::Value;

use crate::waiting::{self, Deadline, SharedClock};

/// 始まるのを待つ上限(画面の要求)。**眠っていたあいだは数えない**(`waiting::Deadline`)
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(600);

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
#[derive(Clone, Debug, Default)]
pub struct Failure {
    pub message: String,
    pub hint: String,
    pub log_dir: String,
    /// 連携契約の理由の種類(`config_error` など)。分からなければ空
    pub code: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// まだ起こしていない / 起動待ち
    Starting,
    /// 要求を受け付けている
    Started,
    /// 終わった(終了してよいと言われた・落ちた・起動できなかった)
    Ended,
}

/// ツールごとの決まり
#[derive(Clone, Debug)]
pub struct Spec {
    /// ツールの名前(記録用)
    pub id: String,
    /// 終わるとき・立て直すとき、後始末が済むのを待つ上限
    pub exit_grace: Duration,
}

struct State {
    phase: Phase,
    failure: Option<Failure>,
    /// 何代目か。**立て直したら増える。** 前の代の知らせ(終わった・
    /// 終了してよい)を今の代のものと取り違えないために使う
    generation: u64,
    /// この代を起こし始めたか(開いたタブのツールだけ起こす)
    launched: bool,
    /// 「終了してよい」を言ってから終わったか(落ちたのと区別する)
    said_quit: bool,
}

type Hook = Mutex<Option<Box<dyn Fn() + Send + Sync>>>;

/// ツールの作り方
pub type Maker = Box<dyn Fn(native::Tell, String) -> Arc<dyn Inside> + Send + Sync>;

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

pub struct Bridge {
    spec: Spec,
    token: String,
    state: Mutex<State>,
    changed: Condvar,
    on_quit: Hook,
    /// 「確認なしで全部を閉じて」(管理者以外停止。入口だけが言う)
    on_remote_stop: Hook,
    maker: Mutex<Option<Maker>>,
    within: Mutex<Option<Arc<Within>>>,
    /// 待ちの締め切りを測る時計(試験は止まっていた時間を差し込める時計を渡す)
    clock: SharedClock,
}

impl Bridge {
    pub fn new(spec: Spec, token: String) -> Arc<Self> {
        Self::with_clock(spec, token, waiting::system_clock())
    }

    /// 時計を指定して作る(試験用)
    pub(crate) fn with_clock(spec: Spec, token: String, clock: SharedClock) -> Arc<Self> {
        Arc::new(Self {
            spec,
            token,
            state: Mutex::new(State { phase: Phase::Starting, failure: None, generation: 0, launched: false, said_quit: false }),
            changed: Condvar::new(),
            on_quit: Mutex::new(None),
            on_remote_stop: Mutex::new(None),
            maker: Mutex::new(None),
            within: Mutex::new(None),
            clock,
        })
    }

    /// 起きていた時間で数える締め切り
    fn deadline(&self, limit: Duration) -> Deadline {
        Deadline::new(limit, self.clock.clone())
    }

    pub fn exit_grace(&self) -> Duration {
        self.spec.exit_grace
    }

    /// ツールの作り方を決める(起こす前に1度だけ)
    pub fn set_maker(&self, maker: Maker) {
        *self.maker.lock().unwrap() = Some(maker);
    }

    fn within(&self) -> Option<Arc<Within>> {
        self.within.lock().unwrap().clone()
    }

    /// 起こす。起動できなければ、理由を覚えて「終わった」にする
    pub fn start(self: &Arc<Self>) {
        let generation = {
            let mut state = self.state.lock().unwrap();
            state.launched = true;
            state.said_quit = false;
            state.generation
        };
        let weak = Arc::downgrade(self);
        let tell: native::Tell = Arc::new(move |said| {
            let Some(me) = weak.upgrade().filter(|me| me.is_current(generation)) else { return };
            match said {
                Said::RemoteStop => me.tell(&me.on_remote_stop),
                Said::Quit => {
                    me.state.lock().unwrap().said_quit = true;
                    me.changed.notify_all();
                    me.tell(&me.on_quit);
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
        let made = self.maker.lock().unwrap().as_ref().map(|make| make(tell, self.token.clone()));
        let Some(tool) = made else {
            return self.fail(Failure { message: format!("この版が知らないツールです: {}", self.spec.id), ..Failure::default() });
        };
        *self.within.lock().unwrap() = Some(Arc::new(Within { tool: tool.clone(), closing: Mutex::new(false), closed: Arc::default() }));
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tool.start()));
        match started.unwrap_or_else(|_| Err(native::Failure { message: "起動の途中で止まりました".into(), hint: "「もう一度開く」を押してください。続けて起きるときは、ログを担当に送ってください。".into(), ..Default::default() })) {
            Ok(()) => self.set_phase(Phase::Started, None),
            Err(f) => {
                self.within.lock().unwrap().take();
                self.fail(Failure { message: f.message, hint: f.hint, log_dir: f.log_dir, code: String::new() });
            }
        }
    }

    fn fail(&self, failure: Failure) {
        self.shell_log(&format!("起動できない: {} / {}", failure.message, failure.hint.replace('\n', " ")));
        self.set_phase(Phase::Ended, Some(failure));
    }

    fn tell(&self, hook: &Hook) {
        if let Some(f) = hook.lock().unwrap().as_ref() {
            f();
        }
    }

    /// 「終了してよい」と言われたときに呼ぶもの
    pub fn set_on_quit(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_quit.lock().unwrap() = Some(Box::new(f));
    }

    /// 「確認なしで全部を閉じて」(`remote_stop`。管理者以外停止)と言われたときに呼ぶもの
    pub fn set_on_remote_stop(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_remote_stop.lock().unwrap() = Some(Box::new(f));
    }

    pub fn shell_log(&self, text: &str) {
        crate::places::shell_log_for(&self.spec, text);
    }

    pub fn phase(&self) -> Phase {
        self.state.lock().unwrap().phase.clone()
    }

    pub fn failure(&self) -> Option<Failure> {
        self.state.lock().unwrap().failure.clone()
    }

    /// 起こし始めたか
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

    /// 要求を1件、合言葉を付けて渡す
    pub fn call(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Result<Reply, String> {
        let mut headers = headers;
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-tool-token"));
        headers.push(("X-Tool-Token".into(), self.token.clone()));
        self.forward(method, path, query, headers, body)
    }

    /// その合言葉は、このツールの画面に渡したものか(ブラウザ版の、外枠が自分で答える口)
    pub fn token_is(&self, given: &str) -> bool {
        !self.token.is_empty() && given.len() == self.token.len() && given.bytes().zip(self.token.bytes()).fold(0, |a, (x, y)| a | (x ^ y)) == 0
    }

    /// 要求を1件、**ヘッダーを足さずに**渡す。ブラウザ版の画面からの要求はこれで渡す ──
    /// 127.0.0.1 へはほかのプログラムも来られるので、合言葉を足すと誰の要求でも通ってしまう
    pub fn forward(&self, method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Result<Reply, String> {
        let within = self.within().filter(|_| self.phase() == Phase::Started).ok_or("処理が動いていません")?;
        let made = within.tool.answer(&alltools_biz::http::Ask::new(method, path, query, headers, body));
        Ok(Reply { status: made.status, headers: made.headers, body: made.body })
    }

    /// JSON を送って JSON で受け取る(外枠が自分で訊くとき)。Origin は付けない。
    /// `limit` を過ぎたら待たない(処理そのものは続く)
    pub fn call_json(self: &Arc<Self>, method: &str, path: &str, body: &Value, limit: Duration) -> Result<(u16, Value), String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (me, method, path, data) = (self.clone(), method.to_string(), path.to_string(), body.to_string());
        thread::spawn(move || {
            let headers = vec![("Host".into(), "app.localhost".into()), ("Content-Type".into(), "application/json".into()), ("Accept".into(), "application/json".into())];
            let _ = tx.send(me.call(&method, &path, "", headers, data.as_bytes()));
        });
        let reply = waiting::recv_until(&rx, &mut self.deadline(limit)).map_err(|_| "応答がありません".to_string())??;
        Ok((reply.status, serde_json::from_slice(&reply.body).unwrap_or(Value::Null)))
    }

    fn is_current(&self, generation: u64) -> bool {
        self.state.lock().unwrap().generation == generation
    }

    /// **このツールだけを立て直す**(窓は閉じない)。看板のモード切替・「もう一度開く」で使う。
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
        self.start();
    }

    /// 終える。後始末が済むのを待つ(`grace` を過ぎたら待たない)
    pub fn shutdown(&self, grace: Duration) {
        self.close_and_wait(grace);
        let mut state = self.state.lock().unwrap();
        if state.phase != Phase::Ended && state.launched {
            state.phase = Phase::Ended;
            self.changed.notify_all();
        }
    }

    /// 後始末を始めてもらい、**済むのを待つだけ**(捨てない)。済んでいれば `true`。
    /// ふつうの `--stop` で使う(書き戻しの途中でも、最後まで済ませてもらう)
    pub fn close_gently(&self, limit: Duration) -> bool {
        let Some(within) = self.within() else { return true };
        within.begin_close();
        within.wait_closed(&mut self.deadline(limit))
    }

    fn close_and_wait(&self, grace: Duration) {
        if let Some(within) = self.within() {
            within.begin_close();
            within.wait_closed(&mut self.deadline(grace));
            self.within.lock().unwrap().take();
        }
    }
}

/// 起動ごとの合言葉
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


/// ほかの組み立て(`stopping.rs` など)の試験から使う、ツールの代わり
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use alltools_biz::http::{Answer, Ask};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 試験が上げるまで待たせる札
    #[derive(Default)]
    pub struct Gate(Mutex<bool>, Condvar);

    impl Gate {
        pub fn open() -> Arc<Self> {
            let gate = Arc::<Self>::default();
            gate.lift();
            gate
        }
        pub fn lift(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
        fn pass(&self) {
            drop(self.1.wait_while(self.0.lock().unwrap(), |open| !*open).unwrap());
        }
    }

    /// 小さなツール。起こすたびに番号が増える
    pub struct Little {
        pub made: AtomicUsize,
        pub closed: AtomicBool,
        pub starting: Arc<Gate>,
        pub closing: Arc<Gate>,
        pub slow: Arc<Gate>,
        pub broken: Option<native::Failure>,
        pub panics: bool,
    }

    impl Default for Little {
        fn default() -> Self {
            Self { made: AtomicUsize::new(0), closed: AtomicBool::new(false), starting: Gate::open(), closing: Gate::open(), slow: Gate::open(), broken: None, panics: false }
        }
    }

    struct One {
        of: Arc<Little>,
        number: usize,
        tell: native::Tell,
    }

    impl Inside for One {
        fn start(self: Arc<Self>) -> Result<(), native::Failure> {
            self.of.starting.pass();
            assert!(!self.of.panics, "起動の途中で壊れた");
            self.of.broken.clone().map_or(Ok(()), Err)
        }
        fn answer(&self, ask: &Ask) -> Answer {
            match ask.path.as_str() {
                "/api/slow" => self.of.slow.pass(),
                "/api/say-remote-stop" => (self.tell)(Said::RemoteStop),
                "/api/shutdown" => (self.tell)(Said::Quit),
                _ => {}
            }
            let token = ask.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("x-tool-token")).map(|(_, v)| v.clone());
            let body = serde_json::json!({"number": self.number, "path": ask.path, "body": String::from_utf8_lossy(&ask.body), "token": token});
            let mut made = Answer::new(200, "application/json", body.to_string());
            made.headers.push(("X-Ok".into(), "1".into()));
            made
        }
        fn close(&self) {
            self.of.closing.pass();
            self.of.closed.store(true, Ordering::SeqCst);
        }
    }

    pub fn with(little: Little, clock: SharedClock) -> (Arc<Bridge>, Arc<Little>) {
        let little = Arc::new(little);
        let bridge = Bridge::with_clock(Spec { id: "little".into(), exit_grace: Duration::from_secs(3) }, "合言葉".into(), clock);
        let of = little.clone();
        bridge.set_maker(Box::new(move |tell, _| {
            let number = of.made.fetch_add(1, Ordering::SeqCst) + 1;
            Arc::new(One { of: of.clone(), number, tell })
        }));
        (bridge, little)
    }

    pub fn fake() -> (Arc<Bridge>, Arc<Little>) {
        with(Little::default(), waiting::system_clock())
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{fake, with, Gate, Little};
    use super::*;
    use crate::waiting::testing::FakeClock;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn flag() -> (Arc<AtomicBool>, impl Fn() + Send + Sync + 'static) {
        let flag = Arc::new(AtomicBool::new(false));
        let inner = flag.clone();
        (flag, move || inner.store(true, Ordering::SeqCst))
    }

    fn told(reply: &Reply) -> Value {
        serde_json::from_slice(&reply.body).unwrap()
    }

    /// 待っている側が時計を見ているのを確かめてから蓋を閉じ、起きたことに気づくまで待つ
    fn sleep_while_waiting(clock: &FakeClock) {
        clock.wait_looked(2);
        clock.sleep(Duration::from_secs(3600));
        clock.wait_looked(2);
    }

    #[test]
    fn 合言葉は毎回違い十分に長い() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn 起こして渡して_立て直して_終わる() {
        let (bridge, little) = fake();
        assert!(!bridge.launched(), "開くまでは起こさない");
        assert!(bridge.call("GET", "/", "", vec![], b"").is_err());
        assert!(bridge.ensure_started());
        assert!(!bridge.ensure_started(), "2度は起こさない");
        assert!(bridge.wait_started(Duration::from_secs(10)));

        let first = bridge.call("POST", "/api/mode", "", vec![("X-Tool-Token".into(), "にせ".into())], "{\"mode\":\"warehouse\"}".as_bytes()).unwrap();
        assert_eq!((first.status, first.header("x-ok")), (200, Some("1")));
        let v = told(&first);
        assert_eq!((v["path"].as_str(), v["body"].as_str()), (Some("/api/mode"), Some("{\"mode\":\"warehouse\"}")));
        assert_eq!(v["token"], "合言葉", "外枠が合言葉を付ける");
        let own = bridge.forward("GET", "/", "", vec![("X-Tool-Token".into(), "にせ".into())], b"").unwrap();
        assert_eq!(told(&own)["token"], "にせ", "ブラウザ版の要求には足さない");

        bridge.mark_restarting();
        bridge.finish_restart();
        assert!(little.closed.load(Ordering::SeqCst), "前の代の後始末を済ませてから起こす");
        assert_eq!(bridge.phase(), Phase::Started);
        assert_eq!(told(&bridge.call("GET", "/", "", vec![], b"").unwrap())["number"], 2, "新しい代が答える");

        let (quit, hook) = flag();
        bridge.set_on_quit(hook);
        assert_eq!(bridge.call("POST", "/api/shutdown", "", vec![], b"{}").unwrap().status, 200);
        assert!(bridge.wait_quit(Duration::from_secs(5)));
        assert!(bridge.wait_ended(Duration::from_secs(5)));
        assert!(quit.load(Ordering::SeqCst) && bridge.ended_by_quit());
        assert!(bridge.call("GET", "/", "", vec![], b"").is_err());
    }

    #[test]
    fn 管理者以外停止の知らせで確認なしに閉じる口を呼び_終了してよいとは取り違えない() {
        let (bridge, _) = fake();
        let (asked, hook) = flag();
        bridge.set_on_remote_stop(hook);
        let (quit, hook) = flag();
        bridge.set_on_quit(hook);
        bridge.start();
        assert_eq!(bridge.call("POST", "/api/say-remote-stop", "", vec![], b"{}").unwrap().status, 200);
        assert!(asked.load(Ordering::SeqCst), "入口の「確認なしで閉じて」が届かない");
        assert!(!quit.load(Ordering::SeqCst), "「終了してよい」(確認を出す終わり方)と取り違えた");
        assert_eq!(bridge.phase(), Phase::Started, "入口はまだ動いている(外枠が閉じる)");
    }

    #[test]
    fn 閉じている途中で眠っても_書き戻しを済ませるまで待つ() {
        let (clock, written) = (FakeClock::new(), Arc::<Gate>::default());
        let (bridge, little) = with(Little { closing: written.clone(), ..Little::default() }, clock.clone());
        bridge.start();
        let me = bridge.clone();
        let closing = thread::spawn(move || me.shutdown(me.exit_grace()));
        sleep_while_waiting(&clock);
        assert!(!closing.is_finished(), "起きた直後に待つのをやめた(最後の書き戻しが切れる)");
        written.lift();
        closing.join().unwrap();
        assert!(little.closed.load(Ordering::SeqCst));
    }

    #[test]
    fn 閉じるのを待つのはふつうは上限まで() {
        let (bridge, little) = with(Little { closing: Arc::default(), ..Little::default() }, waiting::system_clock());
        bridge.start();
        let started = Instant::now();
        assert!(!bridge.close_gently(Duration::from_millis(100)));
        bridge.shutdown(Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(20), "上限で進まない");
        assert_eq!(bridge.phase(), Phase::Ended);
        little.closing.lift();
    }

    #[test]
    fn 訊いている途中で眠っても_起きてから届いた答えを使う() {
        let (clock, answered) = (FakeClock::new(), Arc::<Gate>::default());
        let (bridge, _) = with(Little { slow: answered.clone(), ..Little::default() }, clock.clone());
        bridge.start();
        let me = bridge.clone();
        let asking = thread::spawn(move || me.call_json("GET", "/api/slow", &Value::Null, Duration::from_secs(3)));
        sleep_while_waiting(&clock);
        answered.lift();
        assert_eq!(asking.join().unwrap().map(|(status, _)| status), Ok(200), "起きた直後に「応答がありません」にした");
    }

    #[test]
    fn 訊くのはふつうは上限まで() {
        let (bridge, little) = with(Little { slow: Arc::default(), ..Little::default() }, waiting::system_clock());
        bridge.start();
        assert!(bridge.call_json("GET", "/api/slow", &Value::Null, Duration::from_millis(200)).is_err());
        little.slow.lift();
    }

    #[test]
    fn 起動できない理由はツールが言ったとおりに出す() {
        let why = native::Failure { message: "ブラウザ版が動いています".into(), hint: "閉じてから".into(), log_dir: "D:\\logs".into() };
        let (bridge, _) = with(Little { broken: Some(why), ..Little::default() }, waiting::system_clock());
        bridge.start();
        assert_eq!(bridge.phase(), Phase::Ended);
        let failure = bridge.failure().expect("理由がある");
        assert_eq!((failure.message.as_str(), failure.log_dir.as_str()), ("ブラウザ版が動いています", "D:\\logs"));
        assert!(!bridge.ended_by_quit());
    }

    #[test]
    fn 起動の途中で壊れても_起動していますのままにしない() {
        let (bridge, _) = with(Little { panics: true, ..Little::default() }, waiting::system_clock());
        bridge.ensure_started();
        assert!(!bridge.wait_started(Duration::from_secs(5)));
        assert_eq!(bridge.phase(), Phase::Ended);
        assert!(bridge.failure().unwrap().message.contains("起動の途中で止まりました"));
    }

    #[test]
    fn 知らないツールは理由を出す() {
        let bridge = Bridge::new(Spec { id: "none".into(), exit_grace: Duration::from_secs(1) }, "x".into());
        bridge.start();
        assert!(bridge.failure().unwrap().message.contains("none"));
    }
}
