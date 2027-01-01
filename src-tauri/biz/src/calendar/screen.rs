//! 画面は1台につき1つだけ(元: `calendar_app/screen_lock.py`)。2枚目のタブからは書かせない

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Local;

use crate::log;
use crate::pynum::strip;

const NAME: &str = "screen_lock";
/// 心拍がこの長さ無ければ、もう居ない
const STALE: Duration = Duration::from_secs(45);
pub const OTHER: &str = "other_screen";

struct Screen {
    id: String,
    seen: Instant,
    /// 使い始めた時刻(画面に出す)
    since: String,
    /// 裏に回っている。心拍を間引かれるので、途切れても「居ない」とみなさない
    hidden: bool,
}

impl Screen {
    fn stale(&self, now: Instant) -> bool {
        !self.hidden && now.duration_since(self.seen) >= STALE
    }
}

#[derive(Debug, PartialEq)]
pub struct Claimed {
    pub ok: bool,
    pub since: String,
    pub reason: &'static str,
    pub message: String,
}

#[derive(Default)]
pub struct Lock(Mutex<Option<Screen>>);

impl Lock {
    fn held(&self) -> MutexGuard<'_, Option<Screen>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// この画面で使わせてよいか。`force` は「この画面で使う」を押した
    pub fn claim(&self, id: &str, force: bool, now: Instant) -> Claimed {
        let id = strip(id);
        if id.is_empty() {
            return Claimed { ok: false, since: String::new(), reason: "bad_id", message: "画面を識別できませんでした。".into() };
        }
        let mut held = self.held();
        if let Some(s) = held.as_mut() {
            if s.id == id {
                (s.seen, s.hidden) = (now, false);
                return Claimed { ok: true, since: s.since.clone(), reason: "", message: String::new() };
            }
            if !force && !s.stale(now) {
                let place = if s.hidden { "別の画面(裏に回っているタブ)" } else { "別の画面" };
                return Claimed { ok: false, since: s.since.clone(), reason: OTHER, message: format!("この端末では、すでに{place}で開いています。") };
            }
            log::info(NAME, &format!("画面を入れ替えます({})", if force { "取って代わりました" } else { "前の画面の心拍が途切れていました" }));
        }
        let since = Local::now().format("%H:%M:%S").to_string();
        *held = Some(Screen { id: id.into(), seen: now, since: since.clone(), hidden: false });
        Claimed { ok: true, since, reason: "", message: String::new() }
    }

    /// 心拍。いま使ってよい画面か
    pub fn beat(&self, id: &str, hidden: bool, now: Instant) -> bool {
        let id = strip(id);
        let mut held = self.held();
        let Some(s) = held.as_mut().filter(|_| !id.is_empty()) else { return true };
        if s.id != id {
            return false;
        }
        (s.seen, s.hidden) = (now, hidden);
        true
    }

    /// その画面が閉じた。自分が使っていたときだけ空ける
    pub fn release(&self, id: &str) {
        let mut held = self.held();
        if held.as_ref().is_some_and(|s| s.id == strip(id)) {
            *held = None;
            log::info(NAME, "画面が閉じられました。次の画面が使えます");
        }
    }

    /// いま使ってよい画面か(心拍は更新しない)。名前を持たない相手は判定しない
    pub fn allows(&self, id: &str, now: Instant) -> bool {
        let id = strip(id);
        id.is_empty() || self.held().as_ref().is_none_or(|s| s.stale(now) || s.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 使えるのは1枚だけ() {
        let (lock, t0) = (Lock::default(), Instant::now());
        let at = |sec: u64| t0 + Duration::from_secs(sec);
        assert!(lock.allows("a", t0) && lock.beat("a", false, t0), "まだ誰も名乗っていない");
        assert_eq!(lock.claim("  ", false, t0).reason, "bad_id");
        assert!(lock.claim("a", false, t0).ok && lock.claim("a", false, at(1)).ok);
        let no = lock.claim("b", false, at(2));
        assert_eq!((no.ok, no.reason, no.message.as_str()), (false, OTHER, "この端末では、すでに別の画面で開いています。"));
        assert!(!lock.allows("b", at(2)) && !lock.beat("b", false, at(2)) && lock.allows("", at(2)));
        // 裏に回った画面は、心拍が途切れても空けない。表に戻ってから途切れれば空く
        assert!(lock.beat("a", true, at(3)));
        assert!(lock.claim("b", false, at(500)).message.contains("裏に回っているタブ"));
        assert!(lock.beat("a", false, at(500)) && !lock.allows("b", at(544)) && lock.allows("b", at(545)));
        assert!(lock.claim("b", false, at(545)).ok && !lock.beat("a", false, at(546)));
        // 取って代わる・閉じる
        assert!(lock.claim("a", true, at(546)).ok);
        lock.release("b");
        assert!(!lock.allows("b", at(547)));
        lock.release("a");
        assert!(lock.allows("b", at(547)));
    }
}
