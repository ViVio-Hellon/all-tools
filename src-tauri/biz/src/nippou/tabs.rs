//! 打てるタブは1つだけ(元: `logic/tab_lock.py`)。時刻は、止まっていた時間を数えない時計の秒

use serde_json::{json, Value as J};

use crate::pynum::round;

const HEARTBEAT: f64 = 5.0;
const LOST_AFTER: f64 = HEARTBEAT * 3.0;
/// 裏に回っているタブは、合図が来なくても開いているとみなす
const HIDDEN_KEEP: f64 = 7.0 * 24.0 * 3600.0;
const MAX_STAMPS: usize = 200;
const HIDDEN_NOTE: &str = "打てるタブは、いま裏に回っています(別のタブ・最小化した窓)。そちらへ戻れば続きを打てます。閉じてしまった・見つからないときは、下のボタンでこのタブへ移してください";

struct Tab {
    token: String,
    opened: f64,
    seen: f64,
    hidden: bool,
}

/// タブへの答え
pub struct Verdict {
    pub may_edit: bool,
    pub others: usize,
    editor_age: f64,
    editor_hidden: bool,
    stale: bool,
}

impl Verdict {
    pub fn json(&self) -> J {
        json!({"role": if self.may_edit { "editor" } else { "viewer" }, "may_edit": self.may_edit, "others": self.others, "editor_age": round(self.editor_age, 1), "editor_hidden": self.editor_hidden,
            "note": if !self.may_edit && self.editor_hidden { HIDDEN_NOTE } else { "" }, "stale": self.stale, "heartbeat_sec": HEARTBEAT})
    }
}

#[derive(Default)]
pub struct Tabs {
    tabs: Vec<Tab>,
    editor: String,
    /// 画面を出した時刻(古い順)
    loaded: Vec<(String, f64)>,
    last_write: (String, f64),
}

impl Tabs {
    fn sweep(&mut self, now: f64) {
        self.tabs.retain(|t| now - t.seen <= if t.hidden { HIDDEN_KEEP } else { LOST_AFTER });
        if self.find(&self.editor).is_none() {
            self.editor.clear();
        }
    }
    fn find(&self, token: &str) -> Option<usize> {
        self.tabs.iter().position(|t| t.token == token)
    }
    fn loaded_at(&self, token: &str) -> Option<f64> {
        self.loaded.iter().find(|l| l.0 == token).map(|l| l.1)
    }

    fn verdict(&self, token: &str, now: f64) -> Verdict {
        let others = self.tabs.len().saturating_sub(1);
        if self.editor == token {
            return Verdict { may_edit: true, others, editor_age: 0.0, editor_hidden: false, stale: self.stale(token) };
        }
        let holder = self.find(&self.editor).map(|i| &self.tabs[i]);
        Verdict { may_edit: false, others, editor_age: holder.map_or(0.0, |h| now - h.opened), editor_hidden: holder.is_some_and(|h| h.hidden), stale: false }
    }

    fn touch(&mut self, token: &str, now: f64, hidden: bool) {
        match self.find(token) {
            Some(i) => (self.tabs[i].seen, self.tabs[i].hidden) = (now, hidden),
            None if hidden => {}
            None => self.tabs.push(Tab { token: token.into(), opened: now, seen: now, hidden: false }),
        }
    }

    /// 打つタブが無ければ、このタブにする
    fn settle(&mut self, token: &str, hidden: bool) {
        if self.editor.is_empty() && !hidden {
            self.editor = token.into();
        }
    }

    pub fn claim(&mut self, token: &str, now: f64, hidden: bool, loaded: Option<f64>) -> Verdict {
        self.sweep(now);
        self.touch(token, now, hidden);
        let loaded = loaded.filter(|l| *l <= now).unwrap_or(now);
        match self.loaded.iter_mut().find(|l| l.0 == token) {
            Some(old) => old.1 = loaded,
            None => self.loaded.push((token.into(), loaded)),
        }
        let extra = self.loaded.len().saturating_sub(MAX_STAMPS);
        self.loaded.drain(..extra);
        self.settle(token, hidden);
        self.verdict(token, now)
    }

    pub fn ping(&mut self, token: &str, now: f64, hidden: bool) -> Verdict {
        self.sweep(now);
        if self.find(token).is_none() {
            return self.claim(token, now, hidden, self.loaded_at(token));
        }
        self.touch(token, now, hidden);
        self.settle(token, hidden);
        self.verdict(token, now)
    }

    pub fn hide(&mut self, token: &str, now: f64) {
        self.sweep(now);
        if let Some(i) = self.find(token) {
            (self.tabs[i].seen, self.tabs[i].hidden) = (now, true);
        }
    }

    pub fn take(&mut self, token: &str, now: f64) -> Verdict {
        self.sweep(now);
        self.touch(token, now, false);
        self.editor = token.into();
        self.verdict(token, now)
    }

    /// 閉じた。同じタブの新しい画面がもう名乗っていれば、外さない
    pub fn release(&mut self, token: &str, now: f64, loaded: Option<f64>) -> bool {
        if loaded.is_some_and(|l| self.loaded_at(token).is_some_and(|at| at > l)) {
            return false;
        }
        self.tabs.retain(|t| t.token != token);
        self.loaded.retain(|l| l.0 != token);
        if self.editor == token {
            self.editor.clear();
        }
        self.sweep(now);
        true
    }

    pub fn note_write(&mut self, token: &str, now: f64) {
        self.last_write = (token.into(), now);
    }

    /// この画面を出したあとに、別のタブが書いたか
    pub fn stale(&self, token: &str) -> bool {
        let (writer, at) = &self.last_write;
        !token.is_empty() && !writer.is_empty() && writer != token && self.loaded_at(token).is_some_and(|l| *at > l)
    }

    pub fn may_edit(&mut self, token: &str, now: f64) -> bool {
        self.sweep(now);
        self.editor.is_empty() || self.editor == token
    }
}
