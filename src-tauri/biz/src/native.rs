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
    /// 日報複合ツールの exe(試験では空)
    pub exe: String,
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
    let exe = Some(setup.exe.clone()).filter(|t| !t.is_empty());
    Arc::new(move |name| match name {
        "ALLTOOLS_EXE" => exe.clone(),
        "ALLTOOLS_LOCAL_DIR" => Some(local.clone()),
        "ALLTOOLS_ROOT" => Some(bundle.clone()),
        name => std::env::var(name).ok(),
    })
}

/// どのツールも起動のときに使う道具
pub mod kit {
    use std::fs::{File, TryLockError};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::Failure;
    use crate::pyjson::py_repr;
    use crate::pyos::{error_text, file_name};

    pub const WHOLE: &str = "日報複合ツール.json";

    /// 環境変数で決めた場所。空なら `other`
    pub fn from_env(name: &str, other: PathBuf) -> PathBuf {
        std::env::var(name).ok().filter(|t| !t.trim().is_empty()).map_or(other, |t| t.trim().into())
    }

    /// 手元の領域を作り、書けることを確かめる
    pub fn ensure_dirs(local: &Path, names: &[&str]) -> Result<(), Failure> {
        for name in names {
            let dir = local.join(name);
            std::fs::create_dir_all(&dir).map_err(|e| Failure {
                message: format!("作業用フォルダを作れません: {}", error_text(&e, &dir)),
                hint: "書き込みの権限があるか、ディスクの空きがあるか確認してください。".into(), ..Failure::default()
            })?;
        }
        let probe = local.join("runtime").join(".write-test");
        std::fs::write(&probe, "ok").and_then(|_| std::fs::remove_file(&probe)).map_err(|e| Failure {
            message: format!("作業用フォルダに書き込めません: {}", local.display()), hint: crate::pyos::open_text(&e, &probe), ..Failure::default()
        })
    }

    /// ブラウザ版・前の版の Python と取り合う錠(カレンダー・看板・日報)。置き場所は `<手元の領域>/runtime`
    #[derive(Debug)]
    pub struct RuntimeLocks(#[allow(dead_code)] Vec<File>);

    /// デスクトップ版の錠 → ブラウザ版の入口の錠の順に握る。取れなければ「ブラウザ版が動いているか」。
    /// 錠を置けないだけなら止めない。立て直しの終わり際の重なりは、少し待って取り直す
    /// `entrance` は、ブラウザ版の入口の錠も使うツール(看板は、モードごとの印を別に見る)
    pub fn runtime_locks(roots: &[PathBuf], entrance: bool) -> Result<RuntimeLocks, bool> {
        let mut held = vec![];
        for (name, browser, wait) in [("desktop.lock", false, 3000), ("instance.lock", true, 2000)].into_iter().take(1 + usize::from(entrance)) {
            let end = Instant::now() + Duration::from_millis(wait);
            for root in roots {
                let path = root.join("runtime").join(name);
                let opened = std::fs::create_dir_all(root.join("runtime"))
                    .and_then(|_| File::options().read(true).write(true).create(true).truncate(false).open(&path));
                let Ok(file) = opened else { continue };
                loop {
                    match file.try_lock() {
                        Ok(()) => break held.push(file),
                        Err(TryLockError::Error(_)) => break,
                        Err(TryLockError::WouldBlock) if Instant::now() >= end => return Err(browser),
                        Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }
        }
        Ok(RuntimeLocks(held))
    }

    /// 錠を取れなかった理由。`browser` ならブラウザ版が動いている
    pub fn already_running(name: &str, browser: bool) -> Failure {
        let (message, hint) = if browser {
            (format!("{name}のブラウザ版が動いています"), "ブラウザ版とデスクトップ版は同時には使えません。\
              ブラウザの画面の「終了」(または stop.bat)で閉じてから、このタブの「もう一度開く」を押してください。")
        } else {
            (format!("{name}がほかの窓で動いています"), "開いている窓をお使いください。")
        };
        Failure { message, hint: hint.into(), ..Failure::default() }
    }

    /// 版の書き方がおかしければ理由。正しければ空
    pub fn version_problem(version: &str, example: &str) -> String {
        let parts: Vec<&str> = version.split('.').collect();
        if parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            return String::new();
        }
        format!("版の書き方が違います: {}。config/app.json の version は「{example}」のように数字3つで書いてください。", py_repr(&version.into()))
    }

    /// 一式の中(`<一式>/tools/<ツール>/配布設定`)なら、置き場所と配り方の一言。違えば空
    pub fn integrated_where(at: &Path) -> String {
        let tool = at.parent().unwrap_or(Path::new(""));
        let inside = tool.parent().is_some_and(|t| file_name(t) == "tools" && t.parent().is_some_and(|r| r.join("config").join("tools.json").is_file()));
        if !inside {
            return String::new();
        }
        format!("日報複合ツールの一式の中の「tools\\{}\\{}」に入っています({})。配るときは一式の scripts\\make_dist.bat を実行してください\
                 (大設定と各ツールの配布設定がまとめて入ります。大設定の「配布設定」に一覧があります)。", file_name(tool), file_name(at), at.display())
    }

    /// 日報複合ツールがまとめた配布設定。`own` は、ツールの配布設定がいつもの場所か
    pub fn integrated_file(bundle: &Path, own: bool) -> Option<PathBuf> {
        match std::env::var("ALLTOOLS_DISTRIBUTION_DIR").ok().filter(|t| !t.trim().is_empty()) {
            Some(custom) => Some(PathBuf::from(custom.trim()).join(WHOLE)),
            None => own.then(|| bundle.join("配布設定").join(WHOLE)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::kit::runtime_locks;

    #[test]
    fn 錠は後から来たほうを断る() {
        let base = std::env::temp_dir().join(format!("alltools_locks_{}", std::process::id()));
        let roots = [base.join("a"), base.join("b")];
        let held = runtime_locks(&roots, true).unwrap();
        assert!(!runtime_locks(&roots[1..], true).unwrap_err(), "ほかの窓");
        drop(held);
        let browser = std::fs::File::create(roots[1].join("runtime/instance.lock")).unwrap();
        browser.lock().unwrap();
        assert!(runtime_locks(&roots, true).unwrap_err(), "ブラウザ版");
        drop(runtime_locks(&roots, false).unwrap());
        drop(browser);
        drop(runtime_locks(&roots, true).unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
