//! 止まっていた時間(スリープ)を数えない時計(元: 日報の `awake_clock.py`)

use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value as J};

use crate::log;
use crate::pynum::round;

/// 見る間隔と、止まっていたとみなす飛び(秒)
pub const TICK: f64 = 2.0;
const JUMP: f64 = 6.0;

struct Resume {
    seconds: f64,
    at: f64,
    counted: bool,
}

#[derive(Default)]
struct State {
    slept: f64,
    last: Option<(f64, f64)>,
    resume: Option<Resume>,
}

#[derive(Default)]
pub struct Awake(Mutex<State>);

impl Awake {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 見張りはじめる。`mono` は止まらない時計、`wall` は壁の時計(秒)
    pub fn start(&self, mono: f64, wall: f64) {
        self.state().last.get_or_insert((mono, wall));
    }

    /// いまの時刻(止まっていた分を引いた秒)
    pub fn observe(&self, mono: f64, wall: f64) -> f64 {
        let mut s = self.state();
        if let Some((last_mono, last_wall)) = s.last {
            s.last = Some((mono, wall));
            let gap = mono - last_mono;
            let drift = (wall - last_wall) - gap;
            let found = if gap > JUMP {
                Some(Resume { seconds: gap - TICK, at: wall, counted: true })
            } else if drift > JUMP {
                Some(Resume { seconds: drift, at: wall, counted: false })
            } else {
                None
            };
            if let Some(r) = found {
                s.slept += if r.counted { r.seconds } else { 0.0 };
                log::info("nippou.awake_clock", &format!("スリープ(または一時停止)から戻りました: 約{:.0}秒 止まっていました{}", r.seconds, if r.counted { "(その間は無通信に数えません)" } else { "" }));
                s.resume = Some(r);
            }
        }
        mono - s.slept
    }

    pub fn now(&self) -> f64 {
        let (mono, wall) = clocks();
        self.observe(mono, wall)
    }

    pub fn last_resume(&self) -> J {
        self.state().resume.as_ref().map_or(J::Null, |r| json!({"seconds": round(r.seconds, 1), "at": r.at, "counted": r.counted}))
    }
}

/// 止まらない時計(動き始めてからの秒)と、壁の時計
pub fn clocks() -> (f64, f64) {
    static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    (BEGAN.get_or_init(Instant::now).elapsed().as_secs_f64(), SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()))
}
