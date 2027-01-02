//! 点検表のこの端末の設定(`user_settings.json`)と管理者パスワード。
//! 元: `settings_repository.py` `settings_service.py` `admin_password.py`。
//!
//! **読めないのと、無いのは違う。** 読めないあいだは保存しない(空に足して上書きすると、ほかの設定が消える)

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Local;
use serde_json::{json, Map, Value as J};

use super::conf::text_or_empty;
use super::out::{Out, Refusal};
use crate::admin_password as pw;
use crate::pyjson::dumps_indent;
use crate::pynum::strip;
use crate::pyos::{self, error_text};
use crate::pypath::{confirmed_missing, normpath};

pub type Values = Map<String, J>;

const NAME: &str = "app.settings";
const KEEP_BACKUPS: usize = 10;
const READ_TRIES: u32 = 3;
const WAIT: Duration = Duration::from_millis(100);
const REPLACE_TRIES: u32 = 5;
pub const THEMES: [&str; 2] = ["light", "dark"];

/// 前後の空白・引用符を除き、区切りを整える
pub fn normalize_folder(path: &str) -> String {
    let text = strip(strip(path).trim_matches('"'));
    if text.is_empty() { String::new() } else { normpath(text) }
}

struct Held {
    data: Values,
    /// 読めなかった理由(読めた・無いなら空)
    error: String,
}

pub struct Settings {
    path: PathBuf,
    backup: PathBuf,
    default_root: String,
    /// 模擬モードの見本フォルダ
    forced_root: String,
    out: Arc<Out>,
    held: Mutex<Held>,
}

fn unreadable(detail: &str) -> Refusal {
    Refusal::new(503, "SETTINGS_UNREADABLE", "この端末の設定ファイルを読めないため、保存しませんでした。\
                 少し待ってもう一度試してください(続くときはファイルの中身・権限を確かめてください)。").detail(detail)
}

impl Settings {
    pub fn open(data_dir: PathBuf, backup: PathBuf, default_root: &str, forced_root: &str, out: Arc<Out>) -> Self {
        let me = Self {
            path: data_dir.join("user_settings.json"),
            backup,
            default_root: normalize_folder(default_root),
            forced_root: normalize_folder(forced_root),
            out,
            held: Mutex::new(Held { data: Values::new(), error: String::new() }),
        };
        match me.load() {
            Ok(data) => me.held().data = me.migrate_theme(data),
            Err(why) => {
                me.out.warn(NAME, format!("この端末の設定ファイルを読めません(読めるまで保存しません): {why}"));
                me.held().error = why;
            }
        }
        me
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load(&self) -> Result<Values, String> {
        let at = |why: String| format!("{}: {why}", self.path.display());
        let mut last = String::new();
        for turn in 0..READ_TRIES {
            if turn > 0 {
                std::thread::sleep(WAIT);
            }
            match std::fs::read_to_string(&self.path) {
                Ok(text) => {
                    return match crate::pyjson_read::loads(&text) {
                        Ok(J::Object(o)) => Ok(o),
                        Ok(_) => Err(at("中身の形が違います".into())),
                        Err(e) => Err(at(format!("中身が壊れています: {e}"))),
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_missing(&self.path) => return Ok(Values::new()),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(at(format!("中身が壊れています: {e}"))),
                Err(e) => last = crate::pyos::open_text(&e, &self.path),
            }
        }
        Err(at(last))
    }

    fn save(&self, data: &Values) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        self.keep_backup();
        let tmp = pyos::with_suffix(&self.path, ".tmp");
        std::fs::write(&tmp, pyos::os_text(&dumps_indent(&J::Object(data.clone()), 2)))?;
        pyos::replace(&tmp, &self.path, REPLACE_TRIES, WAIT)
    }

    /// 変える前の写し(失敗しても保存は止めない)
    fn keep_backup(&self) {
        if !self.path.is_file() || std::fs::create_dir_all(&self.backup).is_err() {
            return;
        }
        let name = format!("user_settings_{}.json", Local::now().format("%Y%m%d_%H%M%S_%6f"));
        if std::fs::copy(&self.path, self.backup.join(name)).is_err() {
            return;
        }
        let Ok(list) = std::fs::read_dir(&self.backup) else { return };
        let mut names: Vec<String> = list.flatten().map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("user_settings_")).collect();
        names.sort();
        let extra = names.len().saturating_sub(KEEP_BACKUPS);
        for old in &names[..extra] {
            let _ = std::fs::remove_file(self.backup.join(old));
        }
    }

    /// 前の版の `dark_mode` を1度だけ移す。ライトは既定の値なので「選んだ」に数えない
    fn migrate_theme(&self, mut data: Values) -> Values {
        let Some(old) = data.shift_remove("dark_mode") else { return data };
        let chosen = |d: &Values| d.get("theme_choice").and_then(J::as_str).is_some_and(|t| THEMES.contains(&t));
        if old == J::Bool(true) && !chosen(&data) {
            data.insert("theme_choice".into(), "dark".into());
        }
        if let Err(e) = self.save(&data) {
            self.out.warn(NAME, format!("前の版の明暗の設定を移せませんでした: {}", error_text(&e, &self.path)));
        }
        let to = if data.get("theme_choice") == Some(&"dark".into()) { "ダークを選んだもの" } else { "既定(大設定に従う)" };
        self.out.info(NAME, format!("前の版の明暗の設定(dark_mode={})を移しました: {to}", crate::pyjson::py_str(&old)));
        data
    }

    /// 読めていなければ読み直す。それでも読めなければ断る
    pub fn ensure_readable(&self) -> Result<(), Refusal> {
        if self.held().error.is_empty() {
            return Ok(());
        }
        let data = self.load().map_err(|why| {
            self.held().error = why.clone();
            unreadable(&why)
        })?;
        let data = self.migrate_theme(data);
        *self.held() = Held { data, error: String::new() };
        self.out.info(NAME, "この端末の設定ファイルを読めました(保存できます)");
        Ok(())
    }

    pub fn load_error(&self) -> String {
        self.held().error.clone()
    }

    /// この端末で変えた項目だけ
    pub fn values(&self) -> Values {
        self.held().data.clone()
    }

    pub fn get(&self, key: &str) -> Option<J> {
        self.held().data.get(key).cloned()
    }

    fn user_root(&self) -> String {
        normalize_folder(&text_or_empty(self.held().data.get("root_folder")))
    }

    pub fn effective_root(&self) -> String {
        if !self.forced_root.is_empty() {
            return self.forced_root.clone();
        }
        Some(self.user_root()).filter(|r| !r.is_empty()).unwrap_or_else(|| self.default_root.clone())
    }

    pub fn theme_choice(&self) -> String {
        self.get("theme_choice").and_then(|v| v.as_str().filter(|t| THEMES.contains(t)).map(String::from))
            .unwrap_or_else(|| "default".into())
    }

    pub fn to_dict(&self) -> J {
        let theme = self.theme_choice();
        let source = match (self.forced_root.is_empty(), self.user_root().is_empty()) {
            (false, _) => "demo",
            (true, false) => "user",
            (true, true) => "config",
        };
        json!({"root_folder": self.effective_root(), "root_folder_default": self.default_root,
               "root_folder_source": source, "dark_mode": theme == "dark", "theme": theme})
    }

    /// 読める状態で中身を直して書く。書けなければ、覚えている値も変えない
    fn change(&self, work: impl FnOnce(&mut Values)) -> Result<(), Refusal> {
        self.ensure_readable()?;
        let mut held = self.held();
        let mut data = held.data.clone();
        work(&mut data);
        self.save(&data).map_err(|e| Refusal::server(error_text(&e, &self.path)))?;
        held.data = data;
        Ok(())
    }

    /// まとめて保存する。`null` は消す(既定に戻る)
    pub fn put_many(&self, values: Values) -> Result<(), Refusal> {
        self.change(|data| {
            for (key, value) in values {
                if value.is_null() {
                    data.shift_remove(&key);
                } else {
                    data.insert(key, value);
                }
            }
        })
    }

    pub fn put(&self, key: &str, value: J) -> Result<(), Refusal> {
        self.put_many(Values::from_iter([(key.to_string(), value)]))
    }

    /// 点検表フォルダ(`None` で既定に戻す)
    pub fn set_root(&self, folder: Option<&str>) -> Result<(), Refusal> {
        let folder = folder.map(normalize_folder);
        self.put("root_folder", folder.clone().map_or(J::Null, J::from))?;
        self.out.info(NAME, folder.map_or_else(|| "点検表ルートフォルダを既定値に戻しました".to_string(),
                                               |f| format!("点検表ルートフォルダを変更しました: {f}")));
        Ok(())
    }

    /// `default` は覚えを消す(大設定の既定に従う)
    pub fn set_theme(&self, theme: &str) -> Result<(), Refusal> {
        self.put("theme_choice", if theme == "default" { J::Null } else { theme.into() })
    }
}

/// 管理者パスワード。**照合はここでしかしない。** 既定の値は Python から受け取る(ここに書かない)
pub struct Admin {
    pub settings: Arc<Settings>,
    pub default: String,
    pub out: Arc<Out>,
}

const ADMIN: &str = "app.admin";

impl Admin {
    fn stored(&self) -> Option<String> {
        self.settings.get(pw::KEY).and_then(|v| v.as_str().filter(|s| !strip(s).is_empty()).map(String::from))
    }

    pub fn is_custom(&self) -> bool {
        self.stored().is_some()
    }

    pub fn verify(&self, password: &str) -> Result<bool, Refusal> {
        self.settings.ensure_readable()?;
        Ok(pw::verify(password, self.stored().as_deref(), &self.default))
    }

    pub fn change(&self, current: &str, new: &str, confirm: &str, salt: &[u8]) -> Result<&'static str, Refusal> {
        if !self.verify(current)? {
            self.out.warn(ADMIN, "管理者パスワードの変更に失敗しました(いまの値が違う)");
            return Err(Refusal::new(400, "wrong_password", "いまのパスワードが違います。"));
        }
        pw::new_password_problem(new, confirm).map_err(|r| Refusal::new(400, r.reason, r.message))?;
        if self.verify(new)? {
            return Err(Refusal::new(400, "same", "いまと同じパスワードです。"));
        }
        self.settings.put(pw::KEY, pw::encode(new, salt, pw::ITERATIONS).into())?;
        self.out.info(ADMIN, "管理者パスワードを変更しました");
        Ok("管理者パスワードを変えました。")
    }

    pub fn reset(&self, current: &str) -> Result<&'static str, Refusal> {
        if !self.verify(current)? {
            return Err(Refusal::new(400, "wrong_password", "いまのパスワードが違います。"));
        }
        self.settings.put(pw::KEY, J::Null)?;
        self.out.info(ADMIN, "管理者パスワードを既定に戻しました");
        Ok("既定のパスワードに戻しました。")
    }
}
