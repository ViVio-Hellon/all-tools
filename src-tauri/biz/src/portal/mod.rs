//! 入口(大きなタブ・大設定・タブ表示権限・配布設定・案内表示・管理者以外停止)を、exe の中だけで動かす(Python を起こさない)。
//! 元: `portal/*.py` と `bridge.py`

mod access_guide;
mod catalog;
mod desk;
mod doors;
pub mod exports;
mod guide;
mod guide_rules;
mod rights;
mod rules;
mod settings;
mod shared;
mod ship;
mod stop;

use std::sync::Arc;

pub use catalog::Tool;
pub use desk::Portal;

use crate::remote_stop::{Clock, Env};

/// 4ツールの配布設定を書き出した答え
#[derive(Debug, Clone, Default)]
pub struct Exported {
    pub ok: bool,
    pub message: String,
    pub reason: String,
    pub applied: Vec<String>,
    /// 前に入れていたので、そのまま残したもの
    pub kept: Vec<String>,
}

type Work = Box<dyn FnOnce() + Send>;

/// 外のこと。試験では、決めた答えに替える
pub struct World {
    pub env: Env,
    pub clock: Clock,
    /// 何秒かあとで・別の所でする
    pub later: Arc<dyn Fn(f64, Work) + Send + Sync>,
    pub salt: Arc<dyn Fn() -> [u8; 16] + Send + Sync>,
    /// 管理者以外停止のお願いの番号
    pub fresh: Arc<dyn Fn() -> String + Send + Sync>,
    /// お願いを出してから読み直すまで
    pub settle: f64,
    /// 変えていないときのパスワード(撹拌した値か、試験の値)
    pub first: String,
    pub export: Arc<dyn Fn(&Tool) -> Exported + Send + Sync>,
}

/// 断り。答えにできるもの(`Refused`)と、思わぬ失敗(`Broken`)
pub(crate) enum Stop {
    /// この端末の設定ファイルを読めない(書き換えずに止めた)
    Unreadable(String),
    Broken(String),
}

impl Stop {
    fn text(&self) -> &str {
        match self {
            Stop::Unreadable(t) | Stop::Broken(t) => t,
        }
    }
}

type Kept<T> = Result<T, Stop>;
