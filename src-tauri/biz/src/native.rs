//! exe の中で動くツール(Python を起こさない)と、外枠とのつなぎ目

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::http::{Answer, Ask};

/// 起動できない理由(画面に出す)
#[derive(Debug, Clone, Default)]
pub struct Failure {
    pub message: String,
    pub hint: String,
    pub log_dir: String,
}

/// ツールから外枠への知らせ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// 終了してよい
    Quit,
    /// 確認なしで全部を閉じて(管理者以外停止。入口だけが言う)
    RemoteStop,
}

pub type Tell = Arc<dyn Fn(Said) + Send + Sync>;
/// 同時に動かさない錠。取れなければ「ブラウザ版が動いているか」
pub type Claim = Arc<dyn Fn(&str, &Path) -> Result<Box<dyn Any + Send + Sync>, bool> + Send + Sync>;

#[derive(Clone)]
pub struct Setup {
    /// ツールのフォルダ(`tools/<ツール>`)
    pub dir: PathBuf,
    /// 一式のフォルダ
    pub bundle: PathBuf,
    /// 画面に渡す合言葉
    pub token: String,
    /// `desktop`(窓)か `browser`
    pub view: String,
    pub demo: bool,
    /// 日報複合ツールの手元の領域と、大設定のファイル
    pub alltools_local: PathBuf,
    pub alltools_settings: PathBuf,
    /// どこにも決めていないときの共有のフォルダ
    pub default_shared: String,
    pub claim: Claim,
    pub tell: Tell,
}

/// exe の中のツール。1回の起動で1つ作る
pub trait Inside: Send + Sync {
    /// 要求を受け付けられるところまで進める(残りの準備は裏で続ける)
    fn start(self: Arc<Self>) -> Result<(), Failure>;
    fn answer(&self, ask: &Ask) -> Answer;
    /// 後始末を済ませる。2回目は何もしない
    fn close(&self);
}

/// 環境変数の見え方。外枠が子の Python に渡していた値を重ねる
pub fn env(setup: &Setup) -> crate::remote_stop::Env {
    let (local, bundle) = (setup.alltools_local.display().to_string(), setup.bundle.display().to_string());
    Arc::new(move |name| match name {
        "ALLTOOLS_LOCAL_DIR" => Some(local.clone()),
        "ALLTOOLS_ROOT" => Some(bundle.clone()),
        name => std::env::var(name).ok(),
    })
}
