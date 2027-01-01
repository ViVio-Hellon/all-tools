//! どの画面が持ち主か(元: `kanban/screen.py`)。1つの画面だけが操作できる。持ち主の合図が途切れたら、次の画面へ移す

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use super::presence::tenth;
use crate::log;
use crate::pynum::strip;
use crate::pystr::head;

/// 合図がこれだけ無ければ、居なくなったとみる
const STALE: f64 = 20.0;
/// 裏に回した画面は、合図が間引かれても、これだけは居るとみる
const HIDDEN_MAX: f64 = 24.0 * 3600.0;
/// これより長く誰の合図も無ければ、PC が止まっていた(スリープ)とみて、その間を数えない
const JUMP: f64 = 15.0;
/// 居なくなった画面を覚えておく間(遅れて届いた合図で、よみがえらせない)
const TOMBSTONE: f64 = 120.0;
const MAX_ID: usize = 64;
const ANON: &str = "-";
const LOG: &str = "kanban.screen";

/// 合図への答え
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Claim {
    pub active: bool,
    pub others: usize,
    pub held_sec: f64,
}

#[derive(Clone, Copy)]
struct Seen {
    opened: f64,
    at: f64,
    hidden: bool,
}

#[derive(Default)]
struct Inner {
    seen: HashMap<String, Seen>,
    gone: HashMap<String, f64>,
    holder: String,
    /// 1度でも画面がつながったか
    ever: bool,
    /// 最後に時計を見た時刻
    last: Option<f64>,
}

/// 合図に添えられたこと
#[derive(Default, Clone, Copy)]
pub struct Beat<'a> {
    pub hidden: bool,
    /// ブラウザに捨てられて読み込み直した、前の画面
    pub replaces: &'a str,
    /// 同じタブで読み込み直した、前のページ
    pub reloads: &'a str,
}

pub struct Screens {
    began: Instant,
    inner: Mutex<Inner>,
}

impl Default for Screens {
    fn default() -> Self {
        Self { began: Instant::now(), inner: Mutex::default() }
    }
}

fn short(id: &str) -> String {
    let id = head(strip(id), MAX_ID);
    if id.is_empty() { ANON.into() } else { id.into() }
}

impl Inner {
    /// 止まっていた間を数えないように、時計をずらす
    fn tick(&mut self, now: f64) {
        let gap = self.last.replace(now).map_or(0.0, |last| now - last);
        if gap < JUMP {
            return;
        }
        self.seen.values_mut().for_each(|s| s.at += gap);
        self.gone.values_mut().for_each(|at| *at += gap);
        if self.ever {
            log::info(LOG, &format!("約 {gap:.0} 秒 止まっていました(スリープ・休止から戻った)。そのあいだの時間は、画面が居なくなったと見なすのに数えません"));
        }
    }
    fn prune(&mut self, now: f64) {
        self.seen.retain(|_, s| now - s.at < if s.hidden { HIDDEN_MAX } else { STALE });
        self.gone.retain(|_, at| now - *at < TOMBSTONE);
    }
    fn put(&mut self, id: &str, hidden: bool, now: f64) {
        let opened = self.seen.get(id).map_or(now, |s| s.opened);
        self.seen.insert(id.into(), Seen { opened, at: now, hidden });
        self.ever = true;
    }
    fn claim(&self, id: &str, now: f64) -> Claim {
        Claim { active: self.holder == id, others: self.seen.len().saturating_sub(1), held_sec: self.seen.get(&self.holder).map_or(0.0, |h| tenth(now - h.opened)) }
    }
}

impl Screens {
    fn with<T>(&self, work: impl FnOnce(&mut Inner, f64) -> T) -> T {
        let now = self.began.elapsed().as_secs_f64();
        work(&mut self.inner.lock().unwrap_or_else(|e| e.into_inner()), now)
    }

    pub fn beat(&self, id: &str, b: Beat) -> Claim {
        self.with(|s, now| s.beat(&short(id), b, now))
    }
    /// 「こちらの画面を使う」
    pub fn take_over(&self, id: &str) -> Claim {
        self.with(|s, now| {
            let id = short(id);
            s.tick(now);
            s.prune(now);
            s.put(&id, false, now);
            s.holder.clone_from(&id);
            s.claim(&id, now)
        })
    }
    /// 画面を閉じた
    pub fn leave(&self, id: &str) {
        self.with(|s, now| {
            let id = short(id);
            s.tick(now);
            s.seen.remove(&id);
            if s.holder == id {
                s.holder.clear();
            }
            s.gone.insert(id, now);
            s.prune(now);
        });
    }
    /// 操作してよいか。持ち主が居なければ、誰でもよい
    pub fn is_holder(&self, id: &str) -> bool {
        self.with(|s, now| {
            s.tick(now);
            s.prune(now);
            !s.seen.contains_key(&s.holder) || s.holder == short(id)
        })
    }
}

impl Inner {
    fn beat(&mut self, id: &str, b: Beat, now: f64) -> Claim {
        self.tick(now);
        self.prune(now);
        if b.hidden && self.gone.contains_key(id) && !self.seen.contains_key(id) {
            // 閉じたあとに遅れて届いた「裏に回った」。数えない
            return Claim { active: false, others: self.seen.len(), held_sec: 0.0 };
        }
        let prior = |text: &str| Some(text).filter(|t| !t.is_empty()).map(short).filter(|t| t != id);
        if let Some(old) = prior(b.replaces).filter(|old| self.seen.get(old).is_some_and(|s| s.hidden)) {
            self.take_seat(&old, id);
            log::info(LOG, "捨てられて読み込み直したタブを引き継ぎました");
        }
        if let Some(old) = prior(b.reloads) {
            if self.take_seat(&old, id) {
                log::info(LOG, "同じタブで読み込み直したページが、前のページの席を引き継ぎました");
            }
            self.gone.insert(old, now);
        }
        self.put(id, b.hidden, now);
        match self.seen.get(&self.holder) {
            None => self.holder = id.into(),
            Some(h) if !b.hidden && self.holder != id && h.hidden && now - h.at >= STALE => {
                self.holder = id.into();
                log::info(LOG, "持ち主の画面が裏に回ったままなので、見えている画面へ移しました");
            }
            Some(_) => {}
        }
        self.claim(id, now)
    }
    /// 前のページの席を引き継ぐ。前のページが居たか
    fn take_seat(&mut self, old: &str, id: &str) -> bool {
        if self.holder == old {
            self.holder = id.into();
        }
        self.seen.remove(old).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beat(s: &mut Inner, id: &str, hidden: bool, now: f64) -> (bool, usize) {
        let c = s.beat(id, Beat { hidden, ..Beat::default() }, now);
        (c.active, c.others)
    }

    #[test]
    fn 持ち主は1つで_居なくなれば次へ移る() {
        let s = &mut Inner::default();
        assert_eq!(beat(s, "a", false, 0.0), (true, 0));
        assert_eq!(beat(s, "b", false, 5.0), (false, 1));
        assert_eq!(beat(s, "b", false, 15.0), (false, 1));
        assert_eq!(beat(s, "b", false, 21.0), (true, 0), "a の合図が途切れた");
        assert_eq!(beat(s, "a", false, 22.0), (false, 1));
    }

    #[test]
    fn 裏の持ち主は長く待ち_見えている画面があれば渡す() {
        let s = &mut Inner::default();
        for at in 0..9 {
            beat(s, "a", false, at as f64);
        }
        beat(s, "a", true, 10.0);
        assert_eq!(beat(s, "b", true, 24.0), (false, 1));
        assert_eq!(beat(s, "b", false, 29.0), (false, 1));
        assert_eq!(beat(s, "b", false, 31.0), (true, 1));
    }

    #[test]
    fn 読み込み直したページは席を引き継ぎ_閉じた画面はよみがえらない() {
        let s = &mut Inner::default();
        beat(s, "a", false, 0.0);
        assert!(s.beat("b", Beat { reloads: "a", ..Beat::default() }, 1.0).active);
        assert_eq!(beat(s, "a", true, 2.0), (false, 1), "遅れて届いた合図");
        assert_eq!(s.seen.len(), 1);
    }

    #[test]
    fn 眠っていた間は数えない() {
        let s = &mut Inner::default();
        beat(s, "a", false, 0.0);
        beat(s, "b", false, 1.0);
        assert_eq!(beat(s, "b", false, 1000.0), (false, 1));
    }
}
