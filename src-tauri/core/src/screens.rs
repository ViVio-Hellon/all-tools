//! 開いている画面。
//!
//! 1. **ブラウザ版の見張り**: どの画面がまだ居るか。居なくなったら終わる(`browser.rs`)。
//!    合図は、外枠が全部の画面(入口・各ツール・別タブの帳票と印刷)に差し込む小さな台本
//!    (`alive.js`)が送る ── ツールごとの心拍の形に左右されない
//!    - 閉じた知らせが来た … もう居ない
//!    - 途切れた … 最後の合図が「表」なら3分、「裏」なら7日で閉じたとみなす
//!      (ブラウザは裏のタブを休ませるので、合図が止まる)
//!    - **PC が眠っていた時間は数えない**
//! 2. **止める前の打ちかけ**(`--stop`): 大きなタブの画面に「黙って打ちかけを残して」と頼み、
//!    残せなかったものの呼び名を受け取る。窓でもブラウザ版でも同じ

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::waiting::{self, Deadline};

/// 表に出ていた画面の合図が途切れてから、閉じたとみなすまで
const VISIBLE_KEEP: f64 = 3.0 * 60.0;
/// 裏に回った画面の合図が途切れてから、閉じたとみなすまで(いまの版の決まりのまま)
const HIDDEN_KEEP: f64 = 7.0 * 24.0 * 3600.0;
/// 最後の画面が閉じてから終わるまで。読み直し(F5)は、いったん閉じてすぐ開き直す
const RELOAD_GRACE: f64 = 10.0;
/// 閉じた画面を覚えておく長さ(閉じる間際の「裏に回ります」が後から届いても戻さない)
const GONE_KEEP: f64 = 600.0;
/// 大きなタブの画面の問い合わせを、答えずに持っておく長さ
const HOLD: Duration = Duration::from_secs(20);
/// 問い合わせがこの間に無ければ、その画面には頼まない(居ない)
const POLLED_WITHIN: Duration = Duration::from_secs(75);
/// 問い合わせの途中でつながりが切れた画面を、居ないとみなすまで
const DROPPED: Duration = Duration::from_secs(3);

/// 窓の大きなタブの画面の名前(ブラウザ版は画面が自分で付けた番号)
pub const WINDOW: &str = "window";

#[derive(Default)]
struct Inner {
    /// 起きていた時間(秒)。`tick` が進める
    awake: f64,
    /// (ツール, 画面の番号) → (最後の合図, 裏か)
    screens: HashMap<(String, String), (f64, bool)>,
    gone: HashMap<(String, String), f64>,
    /// 最後に画面の動き(合図・読み込み・閉じた)があったとき
    moved: f64,
    ever: bool,

    // --- 打ちかけの頼み ---
    pages: HashMap<String, Page>,
    asked: u64,
    /// 頼みが出ているあいだだけ: 画面 → 残せなかったもの
    answers: Option<HashMap<String, Vec<String>>>,
    ended: Option<String>,
}

struct Page {
    /// いま持っている問い合わせの数
    polling: u32,
    seen: Instant,
    dropped: bool,
}

pub struct Screens {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// 持っている問い合わせを起こす
    wake: watch::Sender<u64>,
}

impl Default for Screens {
    fn default() -> Self {
        Self { inner: Mutex::default(), changed: Condvar::new(), wake: watch::channel(0).0 }
    }
}

/// 問い合わせへの答え
#[derive(Debug, Clone, PartialEq)]
pub enum Told {
    Nothing,
    /// 打ちかけを残して(頼みの番号)
    Keep(u64),
    /// もう終わった(画面を「終了しました」に替える)
    Ended(String),
}

/// 打ちかけの頼みの結果
#[derive(Debug, Clone, PartialEq)]
pub enum Kept {
    /// 全部の画面が答えた。中身は残せなかったもの(空なら全部残せた・無かった)
    Done(Vec<String>),
    NoAnswer,
}

impl Screens {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn poke(&self) {
        self.changed.notify_all();
        self.wake.send_modify(|n| *n += 1);
    }

    // --------------------------------------------------------------
    // 見張り
    // --------------------------------------------------------------
    /// 時計を進める(見張りが約1秒ごとに呼ぶ)。**大きく空いていたら眠っていたとみなして数えない**
    pub fn tick(&self, passed: Duration) {
        let step = if passed > waiting::JUMP { waiting::SLICE } else { passed };
        self.lock().awake += step.as_secs_f64();
    }

    pub fn alive(&self, tool: &str, page: &str, hidden: bool) {
        if page.is_empty() {
            return;
        }
        let key = (tool.to_string(), page.chars().take(64).collect());
        let mut inner = self.lock();
        let now = inner.awake;
        if hidden && inner.gone.contains_key(&key) {
            return; // 閉じた画面から遅れて届いた「裏に回ります」
        }
        inner.gone.remove(&key);
        inner.screens.insert(key, (now, hidden));
        inner.moved = now;
        inner.ever = true;
    }

    pub fn left(&self, tool: &str, page: &str) {
        let key = (tool.to_string(), page.chars().take(64).collect::<String>());
        let mut inner = self.lock();
        let now = inner.awake;
        inner.screens.remove(&key);
        inner.gone.insert(key, now);
        inner.moved = now;
    }

    /// 画面を読み込みに来た(合図の台本が動く前)
    pub fn loading(&self) {
        let mut inner = self.lock();
        inner.moved = inner.awake;
    }

    /// 使えるようになった。最初の画面を待つ時間はここから数える
    pub fn begin_waiting(&self) {
        self.loading();
    }

    /// だれも見ていないか(終わってよいか)。`first` は最初の画面を待つ長さ
    pub fn nobody(&self, first: Duration) -> bool {
        let mut inner = self.lock();
        let now = inner.awake;
        inner.gone.retain(|_, at| now - *at < GONE_KEEP);
        inner.screens.retain(|_, (at, hidden)| now - *at < if *hidden { HIDDEN_KEEP } else { VISIBLE_KEEP });
        if !inner.screens.is_empty() {
            return false;
        }
        now - inner.moved >= if inner.ever { RELOAD_GRACE } else { first.as_secs_f64() }
    }

    // --------------------------------------------------------------
    // 止める前の打ちかけ
    // --------------------------------------------------------------
    /// 大きなタブの画面の問い合わせ。頼みがあればすぐ、無ければ [`HOLD`] だけ持ってから答える。
    /// 裏のタブはタイマーが1分に1回まで間引かれるので、画面から毎秒訊くのでは間に合わない
    pub async fn poll(&self, page: &str) -> Told {
        let mut woken = self.wake.subscribe();
        let mut polling = Polling::start(self, page);
        let end = tokio::time::Instant::now() + HOLD;
        let told = loop {
            {
                let inner = self.lock();
                if let Some(text) = &inner.ended {
                    break Told::Ended(text.clone());
                }
                if inner.answers.as_ref().is_some_and(|a| !a.contains_key(page)) {
                    break Told::Keep(inner.asked);
                }
            }
            tokio::select! {
                _ = woken.changed() => {}
                _ = tokio::time::sleep_until(end) => break Told::Nothing,
            }
        };
        polling.answered = true;
        told
    }

    /// 大きなタブの画面が閉じた
    pub fn page_left(&self, page: &str) {
        self.lock().pages.remove(page);
        self.poke();
    }

    /// 画面の答え(残せなかったものの呼び名)。その頼みがまだ生きていれば真
    pub fn answer(&self, page: &str, asked: u64, left: Vec<String>) -> bool {
        let taken = {
            let mut inner = self.lock();
            let same = inner.asked == asked;
            match inner.answers.as_mut() {
                Some(answers) if same => {
                    answers.insert(page.to_string(), left);
                    true
                }
                _ => false,
            }
        };
        self.poke();
        taken
    }

    /// 居る画面(窓は `window` を渡す)に頼み、全部の答えを待つ
    pub fn keep_drafts(&self, limit: Duration, window: bool, tell: impl FnOnce(u64)) -> Kept {
        let asked = {
            let mut inner = self.lock();
            inner.asked += 1;
            inner.answers = Some(HashMap::new());
            inner.asked
        };
        self.poke();
        tell(asked);
        let mut deadline = Deadline::after(limit);
        let mut inner = self.lock();
        let kept = loop {
            inner.pages.retain(|_, p| match (p.polling, p.dropped) {
                (0, true) => p.seen.elapsed() < DROPPED,
                (0, false) => p.seen.elapsed() < POLLED_WITHIN,
                _ => true,
            });
            let answers = inner.answers.get_or_insert_with(HashMap::new).clone();
            let waiting = (window && !answers.contains_key(WINDOW)) || inner.pages.keys().any(|p| !answers.contains_key(p));
            if !waiting {
                let mut left: Vec<String> = answers.into_values().flatten().collect();
                left.sort();
                left.dedup();
                break Kept::Done(left);
            }
            let Some(step) = deadline.slice() else { break Kept::NoAnswer };
            inner = self.changed.wait_timeout(inner, step).unwrap_or_else(|e| e.into_inner()).0;
        };
        inner.answers = None;
        kept
    }

    /// 終わる。持っている問い合わせに「終了しました」を返す
    pub fn end(&self, text: &str) {
        self.lock().ended = Some(text.to_string());
        self.poke();
    }
}

/// 問い合わせを持っているあいだの印。**答える前に落ちた = つながりが切れた**(画面が消えた)
struct Polling<'a> {
    screens: &'a Screens,
    page: String,
    answered: bool,
}

impl<'a> Polling<'a> {
    fn start(screens: &'a Screens, page: &str) -> Self {
        let page: String = page.chars().take(64).collect();
        let mut inner = screens.lock();
        let entry = inner.pages.entry(page.clone()).or_insert(Page { polling: 0, seen: Instant::now(), dropped: false });
        entry.polling += 1;
        entry.dropped = false;
        drop(inner);
        Self { screens, page, answered: false }
    }
}

impl Drop for Polling<'_> {
    fn drop(&mut self) {
        let mut inner = self.screens.lock();
        if let Some(entry) = inner.pages.get_mut(&self.page) {
            entry.polling = entry.polling.saturating_sub(1);
            entry.seen = Instant::now();
            entry.dropped = !self.answered;
        }
        drop(inner);
        if !self.answered {
            self.screens.poke();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn pass(s: &Screens, secs: u64) {
        for _ in 0..secs {
            s.tick(Duration::from_secs(1));
        }
    }

    const FIRST: Duration = Duration::from_secs(300);

    #[test]
    fn 最初の画面は決めた時間だけ待つ() {
        let s = Screens::default();
        pass(&s, 299);
        assert!(!s.nobody(FIRST));
        pass(&s, 1);
        assert!(s.nobody(FIRST));
    }

    #[test]
    fn 閉じたらすぐ終わるが_読み直しと別タブの帳票では終わらない() {
        let s = Screens::default();
        s.alive("portal", "a", false);
        s.alive("nippou", "report", false);
        s.left("portal", "a");
        pass(&s, 60);
        assert!(!s.nobody(FIRST), "帳票の画面が残っている");
        s.left("nippou", "report");
        pass(&s, 5);
        s.alive("nippou", "report", true); // 遅れて届いた「裏に回ります」では戻らない
        assert!(!s.nobody(FIRST), "読み直しかもしれない");
        s.loading();
        pass(&s, 9);
        assert!(!s.nobody(FIRST));
        pass(&s, 1);
        assert!(s.nobody(FIRST));
    }

    #[test]
    fn 途切れたら表は3分_裏は7日_眠っていた時間は数えない() {
        let s = Screens::default();
        s.alive("portal", "a", false);
        s.tick(Duration::from_secs(8 * 3600)); // 眠っていた
        pass(&s, 178);
        assert!(!s.nobody(FIRST));
        pass(&s, 2);
        assert!(s.nobody(FIRST));
        s.alive("portal", "b", true);
        pass(&s, 6 * 24 * 3600);
        assert!(!s.nobody(FIRST));
        pass(&s, 24 * 3600 + 1);
        assert!(s.nobody(FIRST));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 打ちかけの頼みは持っている問い合わせにすぐ届く() {
        let s = Arc::new(Screens::default());
        let page = s.clone();
        let asked = tokio::spawn(async move {
            let told = page.poll("p1").await;
            let Told::Keep(n) = told else { panic!("{told:?}") };
            assert!(page.answer("p1", n, vec!["大設定: 置き場所".into()]));
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let asker = s.clone();
        let kept = tokio::task::spawn_blocking(move || asker.keep_drafts(Duration::from_secs(5), false, |_| {})).await.unwrap();
        assert_eq!(kept, Kept::Done(vec!["大設定: 置き場所".into()]));
        asked.await.unwrap();
        s.end("終了しました");
        assert_eq!(s.poll("p1").await, Told::Ended("終了しました".into()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 答えない画面は答えないと言い_消えた画面は待たない() {
        let s = Arc::new(Screens::default());
        let ask = |s: &Arc<Screens>, secs: u64| {
            let s = s.clone();
            tokio::task::spawn_blocking(move || s.keep_drafts(Duration::from_secs(secs), false, |_| {}))
        };
        assert_eq!(ask(&s, 1).await.unwrap(), Kept::Done(vec![]), "画面が1枚も無い");
        let page = s.clone();
        let poll = tokio::spawn(async move {
            page.poll("p").await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(ask(&s, 1).await.unwrap(), Kept::NoAnswer, "受け取ったきり答えない");
        poll.await.unwrap();
        // 問い合わせの途中でつながりが切れた
        let page = s.clone();
        let poll = tokio::spawn(async move {
            page.poll("p").await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        poll.abort();
        let _ = poll.await;
        assert_eq!(ask(&s, 8).await.unwrap(), Kept::Done(vec![]));
    }
}
