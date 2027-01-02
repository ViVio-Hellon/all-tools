//! この端末の大設定(`data/user_settings.json`)。元: `portal/user_settings.py`

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value as J};

use super::{Kept, Stop};
use crate::pyjson::dumps_indent;
use crate::pyjson_read::{decode, loads, without_bom};
use crate::pyos;
use crate::pypath::confirmed_missing;

pub const SHARED_DIR: &str = "shared_db_dir";
pub const SHARED_NAME: &str = "shared_db_name";
pub const ADMIN_PASSWORD: &str = "admin_password";
pub const DISTRIBUTION_APPLIED: &str = "distribution_applied";
pub const THEME: &str = "theme_default";
pub const THEMES: [&str; 2] = ["light", "dark"];
pub const FIRST_CONTACT: &str = "first_contact_min";
pub const FIRST_CONTACT_RANGE: [i64; 2] = [1, 60];
const FIRST_CONTACT_USUAL: i64 = 5;
pub const PYTHON_TOOLS: &str = "python_tools";
/// exe の処理に切り替えたツールと、切り替えた所の説明
pub const RUST_TOOLS: [(&str, &str); 5] = [
    ("inspection", "点検表を探す・一覧・プレビュー・印刷・設定・配布設定"),
    ("calendar", "カレンダーの表示・休みと連絡の登録・履歴・共有との同期・設定・配布設定・マスタ管理・印刷用の1枚"),
    ("kanban", "看板の操作・コメント・共有DB とのやり取り・看板集計・記録の検索・帳票"),
    ("nippou", "日報の月ごとの書き出しと、見るだけの画面(集計・グラフ・標準作業時間・ロットを探す)・VC計算・GW計算・日報の印刷・共有への保存・日ごとの集計CSV・手元DB と控えへの保存"),
    ("portal", "大きなタブ・大設定・タブ表示権限・配布設定・案内表示・管理者以外停止"),
];
const WAIT: Duration = Duration::from_millis(100);

pub type Values = Map<String, J>;

pub struct Settings {
    path: PathBuf,
    one: Mutex<()>,
}

impl Settings {
    pub fn new(path: PathBuf) -> Self {
        Self { path, one: Mutex::default() }
    }

    /// 読めなければ断る(空とみなして書き戻すと、覚えが全部消える)
    pub fn checked(&self) -> Kept<Values> {
        let path = &self.path;
        let no = |cause: &str| Stop::Unreadable(format!("この端末の設定ファイルを読めません({}: {cause})。設定を書き換えずに止めました。\
                                                         少し待ってもう一度試してください(続くときはファイルの中身・権限を確かめてください)", path.display()));
        let broken = |why: &str| no(&format!("中身が壊れています: {why}"));
        let mut last = String::new();
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(WAIT);
            }
            match std::fs::read(path) {
                Ok(bytes) => return match decode(&bytes).and_then(|t| loads(without_bom(t))) {
                    Ok(J::Object(data)) => Ok(data),
                    Ok(_) => Err(no("中身の形が違います")),
                    Err(why) => Err(broken(&why)),
                },
                Err(e) if e.kind() == ErrorKind::NotFound && confirmed_missing(path) => return Ok(Values::new()),
                Err(e) => last = pyos::open_text(&e, path),
            }
        }
        Err(no(&last))
    }

    /// 読めなければ空(見せるだけの所)
    pub fn load(&self) -> Values {
        self.checked().unwrap_or_default()
    }

    pub fn problem(&self) -> String {
        self.checked().err().map_or_else(String::new, |e| e.text().into())
    }

    /// `null` はその項目を消す
    pub fn update(&self, values: Values) -> Kept<()> {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = self.checked()?;
        for (key, value) in values {
            if value.is_null() { drop(data.shift_remove(&key)) } else { drop(data.insert(key, value)) }
        }
        replace_json(&self.path, &dumps_indent(&J::Object(data), 2)).map_err(Stop::Broken)
    }

    pub fn theme(&self) -> &'static str {
        self.load().get(THEME).and_then(|v| THEMES.into_iter().find(|t| v == t)).unwrap_or("light")
    }

    pub fn first_contact(&self) -> i64 {
        let [low, high] = FIRST_CONTACT_RANGE;
        self.load().get(FIRST_CONTACT).and_then(J::as_i64).filter(|n| (low..=high).contains(n)).unwrap_or(FIRST_CONTACT_USUAL)
    }

    /// Python に戻してあるツール
    pub fn python_tools(&self) -> Vec<&'static str> {
        let data = self.load();
        let chosen = data.get(PYTHON_TOOLS).and_then(J::as_array);
        RUST_TOOLS.iter().map(|t| t.0).filter(|id| chosen.is_some_and(|c| c.iter().any(|v| v == id))).collect()
    }
}

/// 隣に作ってから入れ替える(途中で止まっても、半端な中身を残さない)
pub fn replace_json(path: &std::path::Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        pyos::make_dirs(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, pyos::os_text(text)).map_err(|e| pyos::open_text(&e, &tmp))?;
    pyos::replace(&tmp, path, 5, WAIT).map_err(|e| pyos::error_text(&e, &tmp))
}

pub fn one(key: &str, value: impl Into<J>) -> Values {
    Values::from_iter([(key.to_string(), value.into())])
}

/// 置いてある値か(空の字は「無い」)
pub fn present(v: Option<&J>) -> bool {
    v.is_some_and(|v| !v.is_null() && !crate::pynum::strip(&crate::pyjson::py_str(v)).is_empty())
}

pub fn first_contact_range() -> J {
    json!(FIRST_CONTACT_RANGE)
}
