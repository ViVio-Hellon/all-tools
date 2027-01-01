//! 外枠が持っている状態(全ツールの Python・画面・終わり方)。
//!
//! `relay.rs`(画面の要求)・`stopping.rs`(止め方)と、窓の側の `services.rs`(画面からの
//! 頼まれごと)・`closing.rs`(× の終わり方)がこれを共有する。窓そのものは知らない ──
//! 窓への頼みは、窓の側が差し込む [`Hands`] を通す(ブラウザ版には無い)。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::bridge::{self, Bridge, Phase, Spec};
use crate::catalog::{Catalog, Tool};
use crate::{calendar, inspection, kanban, nippou};
use crate::screens::Screens;
use crate::waiting::{self, Deadline, SharedClock};

/// 外枠の exe の名前(案内に出す)
pub const EXE_LABEL: &str = "日報複合ツール.exe(AllTools.exe)";

/// 大きなタブの画面が「待っています」(本人に訊いている・ツールの画面の返事を待っている)と
/// 言ってきたあと、「済んだ」を待つ上限。来なければ**閉じない**(画面が固まった)。
/// 画面の側の上限(shell.js の `ACKED_MS`、10分)より長くしておく
pub const PREPARE_WAITING_LIMIT: Duration = Duration::from_secs(30 * 60);

/// 入口の Python が落ちたとき、自分で起こし直す回数の上限(この時間のうちに)。
/// 起こしてもすぐ落ちる(壊れている)ときに、起こし続けない
const PORTAL_RESTARTS: usize = 3;
const PORTAL_RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);

/// 大きなタブの画面からの、終える前の返事
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prepared {
    /// 待っている(本人に訊いている・ツールの画面が「受けた」)。**短い上限で見切らない**
    Waiting,
    /// 済んだ。`false` は「閉じない」
    Done(bool),
}

/// 終える前の返事を待つ。
///
/// - 「待っています」が来る前に `limit` が過ぎた(画面が固まっている・居ない) → 閉じてよい
///   (窓が閉じられなくなるよりよい)
/// - 「待っています」が来たら、`after_ack` まで「済んだ」を待つ。過ぎたら**閉じない**
///
/// 以前は「受けた」が来ても 15 秒で見切って閉じていた ── 日報が「置けませんでした。
/// 続けますか?」と訊いて本人が読んでいるあいだに、窓が閉じた。打った行が消えることが
/// ありました。
///
/// **待ちのあいだに PC が眠っても、眠っていたあいだは数えない**(`waiting::Deadline`)。
/// 「続けますか?」を出したまま蓋を閉じ、起きた直後に「済まない」とみなして閉じるのを
/// やめる(または返事を待たずに閉じる)ことがない。
pub fn wait_prepared(rx: &Receiver<Prepared>, limit: Duration, after_ack: Duration) -> bool {
    wait_prepared_with(rx, limit, after_ack, waiting::system_clock())
}

/// 時計を指定して待つ(試験は止まっていた時間を差し込める時計を渡す)
pub(crate) fn wait_prepared_with(rx: &Receiver<Prepared>, limit: Duration, after_ack: Duration, clock: SharedClock) -> bool {
    let mut deadline = Deadline::new(limit, clock);
    let mut acked = false;
    loop {
        match waiting::recv_until(rx, &mut deadline) {
            Ok(Prepared::Done(ok)) => return ok,
            Ok(Prepared::Waiting) => {
                if !acked {
                    acked = true;
                    deadline.restart(after_ack);
                }
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return !acked,
        }
    }
}

/// どこに画面を出しているか
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// 窓(独自の宛先。ポートは開かない)
    Window,
    /// ブラウザ。ツールの名前 → 待ち受けている番号(127.0.0.1)
    Browser(HashMap<String, u16>),
}

impl View {
    pub fn mode(&self) -> &'static str {
        match self {
            View::Window => "desktop",
            View::Browser(_) => "browser",
        }
    }

    pub fn port(&self, id: &str) -> Option<u16> {
        match self {
            View::Window => None,
            View::Browser(ports) => ports.get(id).copied(),
        }
    }
}

type Say = Box<dyn Fn(&str) + Send + Sync>;

/// 窓の側にしかできないこと(ブラウザ版では差し込まない)
pub struct Hands {
    /// 大きなタブの画面へ JS を渡す
    pub tell_shell: Say,
    /// そのツールの帳票などの窓を全部閉じる
    pub close_windows_of: Say,
}

pub struct Shell {
    pub root: PathBuf,
    pub catalog: Catalog,
    pub view: View,
    /// 開いている画面と、止める前に打ちかけを置いてもらうやりとり
    pub screens: Screens,
    bridges: HashMap<String, Arc<Bridge>>,
    hands: OnceLock<Hands>,
    /// 終わり方の途中か(× を何度押しても、確認は1つだけ)
    pub closing: AtomicBool,
    /// 全部の Python を終えているところ(標準入力を閉じた入口が「落ちた」に見えても起こし直さない)
    exiting: AtomicBool,
    /// 終わると決めた(画面からの書き込みをもう受けない)
    leaving: AtomicBool,
    /// 点検表の、exe が受け持つ業務
    pub inspection: Arc<inspection::Front>,
    pub inspection_secret: String,
    /// カレンダーの、exe が受け持つ業務
    pub calendar: Arc<calendar::Front>,
    /// ブラウザ版: 最初の画面を待つ長さ(分。大設定の値。入口の Python が教える)
    first_contact_min: AtomicU64,
    /// 管理者以外停止で、確認なしに閉じているところ([`crate::closing::force_close`]。1度だけ)
    pub remote_stopping: AtomicBool,
    /// 帳票などの窓に付ける番号
    windows: AtomicU64,
    /// 埋め込みの台本(`portal/static/js/embed.js`)。書き換わったら読み直す
    shim: Mutex<Option<(SystemTime, String)>>,
    /// 終える前の「打ちかけを置いて」の返事を待っている口([`Shell::prepare_screens`])
    prepared: Mutex<Option<Sender<Prepared>>>,
    /// 窓: 大きなタブの画面が出たか・中身まで出たタブ([`Shell::screen_opened`])
    opened: Mutex<Option<Vec<String>>>,
    /// 入口の Python を自分で起こし直した時刻(起こし続けないため)
    portal_restarts: Mutex<Vec<Instant>>,
}

impl Shell {
    pub fn new(root: PathBuf, catalog: Catalog, demo: bool, view: View) -> Arc<Self> {
        let urls: serde_json::Map<String, serde_json::Value> = catalog
            .tools
            .iter()
            .filter_map(|t| Some((t.id.clone(), format!("http://127.0.0.1:{}/", view.port(&t.id)?).into())))
            .collect();
        let mut bridges = HashMap::new();
        let inspection = Arc::new(inspection::Front::default());
        let mut inspection_secret = String::new();
        let calendar = Arc::new(calendar::Front::default());
        for tool in catalog.all() {
            let mut env = vec![
                ("ALLTOOLS_SHELL".to_string(), "1".to_string()),
                ("ALLTOOLS_TOOL".to_string(), tool.id.clone()),
                ("ALLTOOLS_ROOT".to_string(), root.display().to_string()),
                // 上の ALLTOOLS_SHELL は「標準入出力で中継している」、こちらは「窓かブラウザか」
                ("ALLTOOLS_VIEW".to_string(), view.mode().to_string()),
            ];
            // 日報が裏で集計CSV を比べるとき、この exe を `--csv-check` で起こす
            if let Ok(exe) = std::env::current_exe() {
                env.push(("ALLTOOLS_EXE".to_string(), exe.display().to_string()));
            }
            if tool.is_portal() && !urls.is_empty() {
                env.push(("ALLTOOLS_TOOL_URLS".to_string(), serde_json::Value::Object(urls.clone()).to_string()));
            }
            if let Some(name) = &tool.demo_env {
                env.push((name.clone(), if demo { "1" } else { "0" }.to_string()));
            }
            let secret = bridge::new_token();
            if tool.id == inspection::ID {
                env.push((inspection::ENV.to_string(), secret.clone()));
            }
            if tool.id == calendar::ID {
                env.push((calendar::ENV.to_string(), secret.clone()));
            }
            if tool.id == kanban::ID {
                env.push((kanban::ENV.to_string(), secret.clone()));
            }
            if tool.id == nippou::ID {
                env.push((nippou::ENV.to_string(), secret.clone()));
            }
            let spec = Spec {
                id: tool.id.clone(),
                dir: tool.dir.clone(),
                token_env: tool.token_env(),
                python_envs: vec![tool.python_env(), "ALLTOOLS_PYTHON".to_string()],
                env,
                exit_grace: tool.exit_grace,
                exe_label: EXE_LABEL.to_string(),
            };
            let made = Bridge::new(spec, bridge::new_token());
            if tool.id == inspection::ID {
                inspection_secret = secret.clone();
                let front = inspection.clone();
                made.set_on_closing(move |limit| front.close("アプリの終了", limit.min(Duration::from_secs(60))));
                let (front, weak, secret) = (inspection.clone(), Arc::downgrade(&made), secret.clone());
                made.set_on_ask(move |ask| match (ask, weak.upgrade()) {
                    // 知らせを読むスレッドを止めない(始める仕事は、この通り道を使う)
                    (Some(ask), Some(bridge)) => {
                        let (front, secret) = (front.clone(), secret.clone());
                        thread::spawn(move || front.begin(&bridge, &secret, &ask));
                    }
                    _ => front.forget(),
                });
            }
            if tool.id == calendar::ID {
                let front = calendar.clone();
                made.set_on_closing(move |limit| front.close(limit));
                let (front, weak, secret) = (calendar.clone(), Arc::downgrade(&made), secret.clone());
                made.set_on_ask(move |ask| match (ask, weak.upgrade()) {
                    (Some(ask), Some(bridge)) => front.begin(&bridge, &secret, ask),
                    _ => front.forget(),
                });
            }
            if tool.id == nippou::ID {
                let (weak, secret) = (Arc::downgrade(&made), secret.clone());
                made.set_on_ask(move |ask| if let (Some(ask), Some(bridge)) = (ask, weak.upgrade()) {
                    nippou::begin(&bridge, &secret, ask);
                });
            }
            if tool.id == kanban::ID {
                let front = Arc::new(kanban::Front::default());
                let last = front.clone();
                made.set_on_closing(move |limit| last.close(limit));
                let (weak, secret) = (Arc::downgrade(&made), secret);
                made.set_on_ask(move |ask| match (ask, weak.upgrade()) {
                    (Some(ask), Some(bridge)) => front.begin(&bridge, &secret, ask),
                    _ => front.leave(),
                });
            }
            bridges.insert(tool.id.clone(), made);
        }
        Arc::new(Self {
            root,
            catalog,
            view,
            screens: Screens::default(),
            bridges,
            inspection,
            inspection_secret,
            calendar,
            hands: OnceLock::new(),
            closing: AtomicBool::new(false),
            exiting: AtomicBool::new(false),
            leaving: AtomicBool::new(false),
            first_contact_min: AtomicU64::new(5),
            remote_stopping: AtomicBool::new(false),
            windows: AtomicU64::new(1),
            shim: Mutex::new(None),
            prepared: Mutex::new(None),
            opened: Mutex::new(None),
            portal_restarts: Mutex::new(Vec::new()),
        })
    }

    /// 終える前に、**各ツールの画面に打ちかけを置いてもらう**(日報の入力中の行など)。
    ///
    ///     デスクトップ版の窓の×・終了では、日報の打ちかけはまだ保存されません:
    ///     保存するようにしてください
    ///
    /// 画面のデータは Python には無く、画面の中にしか無い。大きなタブの画面に頼み
    /// (`window.__shell.prepareClose()` → 各ツールの枠へ)、返事([`Shell::screens_prepared`])
    /// を待つ。`false`(置けずに「閉じない」を選ばれた)なら終えない。
    /// 返事が来ない(画面が固まっている)ときは上限で進む ── 窓が閉じられなくなるよりよい。
    /// ただし画面が「待っています」と言ってきたら、短い上限では見切らない([`wait_prepared`])
    pub fn prepare_screens(&self, limit: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if let Ok(mut slot) = self.prepared.lock() {
            *slot = Some(tx);
        }
        self.tell_shell("window.__shell && window.__shell.prepareClose ? window.__shell.prepareClose() : null");
        let answer = wait_prepared(&rx, limit, PREPARE_WAITING_LIMIT);
        if let Ok(mut slot) = self.prepared.lock() {
            *slot = None;
        }
        answer
    }

    /// 大きなタブの画面からの返事(各ツールの画面が打ちかけを置き終えた・待っている)
    pub fn screens_prepared(&self, answer: Prepared) {
        if let Ok(slot) = self.prepared.lock() {
            if let Some(tx) = slot.as_ref() {
                let _ = tx.send(answer);
            }
        }
    }

    /// 窓: 大きなタブの画面が出た(`shown`: `tool` のタブの中身も出た)
    pub fn screen_opened(&self, tool: &str, shown: bool) {
        let mut slot = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let tools = slot.get_or_insert_with(Vec::new);
        if shown && !tools.iter().any(|t| t == tool) {
            tools.push(tool.into());
        }
    }

    /// 窓に大きなタブの画面が出たか。`tool` を渡せば、そのタブの中身まで出たか
    pub fn is_opened(&self, tool: Option<&str>) -> bool {
        let slot = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().is_some_and(|tools| tool.is_none_or(|t| tools.iter().any(|x| x == t)))
    }

    /// 入口の Python が知らせずに終わった(落ちた)。
    ///
    /// 以前は大きなタブの画面ごと読み直していた(`location.reload()`)── **全タブの
    /// ツールの画面が読み直され、打ちかけが全部消えていた。** とんでもない話である。
    /// 画面は読み直さず、大設定に知らせを出し、**入口の Python だけ**を起こし直す
    /// (画面の部品は exe が返すので、大きなタブの画面はそのまま動く。合言葉も同じ)。
    pub fn portal_lost(self: &Arc<Self>) {
        if self.exiting.load(Ordering::SeqCst) {
            return; // 終えるために標準入力を閉じた(落ちたのではない)
        }
        self.tell_shell("window.__shell && window.__shell.portalLost && window.__shell.portalLost()");
        let allowed = {
            let mut times = self.portal_restarts.lock().unwrap();
            let now = Instant::now();
            times.retain(|at| now.duration_since(*at) < PORTAL_RESTART_WINDOW);
            if times.len() >= PORTAL_RESTARTS {
                false
            } else {
                times.push(now);
                true
            }
        };
        if !allowed {
            crate::places::shell_log(&self.root, "入口の Python が続けて落ちたので、自分では起こし直しません");
            self.tell_shell(&format!(
                "window.__shell && window.__shell.portalDown && window.__shell.portalDown({})",
                js_string("続けて止まったので、自動では起こし直しません。大設定の「もう一度開く」で起こし直せます")
            ));
            return;
        }
        self.restart_portal();
    }

    /// 入口の Python だけを起こし直す(画面は読み直さない)。済んだら大きなタブの画面に知らせる
    pub fn restart_portal(self: &Arc<Self>) {
        let bridge = self.portal_bridge().clone();
        bridge.mark_restarting();
        let me = self.clone();
        thread::spawn(move || {
            if me.exiting.load(Ordering::SeqCst) {
                return;
            }
            bridge.finish_restart();
            if bridge.phase() == Phase::Started {
                crate::places::shell_log(&me.root, "入口の Python を起こし直しました(画面は読み直していません)");
                me.tell_shell("window.__shell && window.__shell.portalBack && window.__shell.portalBack()");
            } else {
                let reason = bridge.failure().map(|f| f.message).unwrap_or_default();
                crate::places::shell_log(&me.root, &format!("入口の Python を起こし直せませんでした: {reason}"));
                me.tell_shell(&format!(
                    "window.__shell && window.__shell.portalDown && window.__shell.portalDown({})",
                    js_string(&reason)
                ));
            }
        });
    }

    /// 全部の Python を終えているところか
    pub fn is_exiting(&self) -> bool {
        self.exiting.load(Ordering::SeqCst)
    }

    /// もう起こし直さない(標準入力を閉じた入口が「落ちた」に見えても)
    pub fn set_exiting(&self) {
        self.closing.store(true, Ordering::SeqCst); // 各ツールの「終了してよい」で、×の終わり方を始めない
        self.exiting.store(true, Ordering::SeqCst);
    }

    pub fn is_leaving(&self) -> bool {
        self.leaving.load(Ordering::SeqCst)
    }

    pub fn set_leaving(&self, on: bool) {
        self.leaving.store(on, Ordering::SeqCst);
    }

    pub fn first_contact(&self) -> Duration {
        Duration::from_secs(60 * self.first_contact_min.load(Ordering::SeqCst))
    }

    pub fn set_first_contact_min(&self, min: u64) {
        self.first_contact_min.store(min.max(1), Ordering::SeqCst);
    }

    pub fn set_hands(&self, hands: Hands) {
        let _ = self.hands.set(hands);
    }

    pub fn bridge(&self, id: &str) -> Option<&Arc<Bridge>> {
        self.bridges.get(id)
    }

    pub fn portal_bridge(&self) -> &Arc<Bridge> {
        &self.bridges[crate::catalog::PORTAL]
    }

    /// 入口と全ツールの Python(入口が先)
    pub fn all_bridges(&self) -> Vec<(&Tool, Arc<Bridge>)> {
        self.catalog.all().filter_map(|t| Some((t, self.bridges.get(&t.id)?.clone()))).collect()
    }

    pub fn next_window_number(&self) -> u64 {
        self.windows.fetch_add(1, Ordering::SeqCst)
    }

    /// 大きなタブの画面へ JS を渡す(そのツールのタブを読み直す・状態を知らせる)。
    /// ブラウザ版では何もしない(画面が自分で様子を訊きに来る)
    pub fn tell_shell(&self, js: &str) {
        if let Some(hands) = self.hands.get() {
            (hands.tell_shell)(js);
        }
    }

    /// そのツールの帳票などの窓を全部閉じる(立て直しのとき。ほかのツールの窓には触らない)
    pub fn close_windows_of(&self, tool: &str) {
        if let Some(hands) = self.hands.get() {
            (hands.close_windows_of)(tool);
        }
    }

    /// そのツールの Python だけを起こし直す(窓は閉じない)。
    ///
    /// 看板のモード切替(`restart_app`)と、「もう一度開く」で使う。前の Python は
    /// 最後の書き戻しを済ませてから終わる(待つ上限はツールごと)。
    pub fn restart_tool(self: &Arc<Self>, tool: &str, reload_frame: bool) -> Result<(), String> {
        let bridge = self.bridge(tool).ok_or_else(|| format!("知らないツールです: {tool}"))?.clone();
        // 先に「起動しています」にしておく(直後に読み直した画面が前の代へ行かないように)
        bridge.mark_restarting();
        self.close_windows_of(tool);
        let me = self.clone();
        let id = tool.to_string();
        thread::spawn(move || {
            bridge.finish_restart();
            if reload_frame {
                me.tell_shell(&format!("window.__shell && window.__shell.reloadTool({})", js_string(&id)));
            }
        });
        Ok(())
    }

    /// 埋め込みの台本を、そのツールの名前と入口の宛先を入れて返す。
    ///
    /// `portal/static/js/embed.js` を読む(exe を作り直さずに直せるように)。
    pub fn shim_for(&self, tool: &Tool) -> Option<String> {
        let path = self.root.join("portal").join("static").join("js").join("embed.js");
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
        let mut cache = self.shim.lock().unwrap();
        let fresh = matches!(&*cache, Some((stamp, _)) if *stamp == modified);
        if !fresh {
            let text = std::fs::read_to_string(&path).ok()?;
            *cache = Some((modified, text));
        }
        let text = &cache.as_ref()?.1;
        let filled = text
            .replace("\"__ALLTOOLS_TOOL__\"", &js_string(&tool.id))
            .replace("\"__ALLTOOLS_SHELL__\"", &js_string(&self.catalog.portal.origin()));
        // 台本の中の `</script>` で HTML から抜け出させない
        Some(filled.replace("</", "<\\/"))
    }

    /// そのツールの手元の領域のログ(案内用)
    pub fn log_hint(&self, tool: &Tool) -> String {
        crate::places::log_hint(&tool.local_root())
    }

    /// 状態(大きなタブの印に使う)
    pub fn status(&self) -> Vec<serde_json::Value> {
        self.all_bridges()
            .into_iter()
            .map(|(tool, bridge)| {
                let phase = match bridge.phase() {
                    _ if !bridge.launched() => "idle",
                    Phase::Starting => "starting",
                    Phase::Started => "started",
                    Phase::Ended if bridge.ended_by_quit() => "quit",
                    Phase::Ended => "failed",
                };
                serde_json::json!({"id": tool.id, "phase": phase})
            })
            .collect()
    }

    /// 全部の Python を終える(並べて待つ。いちばん長いツールの分だけ掛かる)
    pub fn shutdown_all(&self) {
        self.shutdown_all_within(Duration::MAX);
    }

    /// 同じ。1つのツールを待つ上限を短くできる(`--stop --force`)
    pub fn shutdown_all_within(&self, most: Duration) {
        self.exiting.store(true, Ordering::SeqCst);
        let handles: Vec<_> = self
            .all_bridges()
            .into_iter()
            .filter(|(_, b)| b.launched())
            .map(|(_, bridge)| {
                thread::spawn(move || {
                    let grace = bridge.exit_grace().min(most);
                    bridge.shutdown(grace);
                })
            })
            .collect();
        for handle in handles {
            let _ = handle.join();
        }
    }
}

/// JS の文字列にする(`"` で囲む。`<` も崩す)
pub fn js_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into()).replace('<', "\\u003c")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(80);

    #[test]
    fn 返事が無ければ上限で閉じてよい() {
        let (_tx, rx) = mpsc::channel::<Prepared>();
        assert!(wait_prepared(&rx, SHORT, Duration::from_secs(5)));
    }

    #[test]
    fn 済んだの答えをそのまま返す() {
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Done(false)).unwrap();
        assert!(!wait_prepared(&rx, SHORT, Duration::from_secs(5)));
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Done(true)).unwrap();
        assert!(wait_prepared(&rx, SHORT, Duration::from_secs(5)));
    }

    #[test]
    fn 待っていますのあとは短い上限で見切らない() {
        // 本人が日報の「続けますか?」を読んでいる: 最初の上限を過ぎても待ち、答えを返す
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Waiting).unwrap();
        let later = tx.clone();
        let answer = thread::spawn(move || {
            thread::sleep(SHORT * 3);
            later.send(Prepared::Done(false)).unwrap();
        });
        assert!(!wait_prepared(&rx, SHORT, Duration::from_secs(5)), "本人の「閉じない」");
        answer.join().unwrap();
    }

    #[test]
    fn 待っていますのあと上限が来たら閉じない() {
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Waiting).unwrap();
        assert!(!wait_prepared(&rx, SHORT, SHORT), "受けたのに済まない(画面が固まった)");
        // 画面が居なくなった(読み直された)ときも、受けたあとなら閉じない
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Waiting).unwrap();
        drop(tx);
        assert!(!wait_prepared(&rx, SHORT, Duration::from_secs(5)));
    }

    #[test]
    fn 返事を待つあいだに眠っても_起きてから届いた返事を使う() {
        use crate::waiting::testing::FakeClock;

        // 「待っています」のあと(本人が「続けますか?」を読んでいる)に蓋を閉じた
        let clock = FakeClock::new();
        let (tx, rx) = mpsc::channel();
        tx.send(Prepared::Waiting).unwrap();
        let watcher = clock.clone();
        let answer = thread::spawn(move || {
            watcher.wait_looked(2);
            watcher.sleep(Duration::from_secs(3600));
            watcher.wait_looked(2); // 待っている側が、起きたことに気づいた
            tx.send(Prepared::Done(true)).unwrap();
        });
        assert!(
            wait_prepared_with(&rx, SHORT, Duration::from_secs(3), clock),
            "起きた直後に「済まない」とみなした(本人の「閉じる」を待たずにやめた)"
        );
        answer.join().unwrap();

        // 「待っています」の前に眠っても、起きた直後に「返事が無い」で閉じない
        let clock = FakeClock::new();
        let (tx, rx) = mpsc::channel();
        let watcher = clock.clone();
        let answer = thread::spawn(move || {
            watcher.wait_looked(2);
            watcher.sleep(Duration::from_secs(3600));
            watcher.wait_looked(2);
            tx.send(Prepared::Done(false)).unwrap();
        });
        assert!(!wait_prepared_with(&rx, Duration::from_secs(3), SHORT, clock), "画面の「閉じない」を待たずに閉じた");
        answer.join().unwrap();
    }
}
