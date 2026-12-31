//! 点検表(`tools/inspection`)の業務の Rust 版。台帳の 点1(探す・一覧・設定・配布設定)。
//!
//! 画面の要求のうち [`Business::answer`] が答えるものは、exe が Python に渡さずにここで答える。
//! 設定のファイルと一覧の持ち主はこちらだけ。Python(プレビュー・印刷・ログ)へは、変わるたびに写しを渡す

pub mod browse;
pub mod conf;
pub mod distribution;
pub mod list;
pub mod out;
pub mod scan;
pub mod settings;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value as J};

use conf::{text_or_empty, truthy, Conf};
use distribution::{Distribution, Done, Places};
use list::{List, Tell};
use out::{Out, Refusal};
use settings::{Admin, Settings, Values, THEMES};

use crate::admin_password::{MIN_LENGTH, SALT_BYTES};
use crate::pyjson::py_str;
use crate::pynum::{py_float, strip};
use crate::pypath::normpath;

/// 始めるときに Python から受け取るもの
#[derive(Debug, Clone, Default)]
pub struct Boot {
    pub data_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub config: PathBuf,
    /// 模擬モードの見本フォルダ(模擬でなければ空)
    pub forced_root: String,
    pub demo: bool,
    pub admin_default: String,
    pub places: Places,
}

impl Boot {
    pub fn read(data: &J) -> Option<Boot> {
        let text = |v: &J, k: &str| v.get(k)?.as_str().map(String::from);
        let dist = data.get("distribution")?;
        Some(Boot {
            data_dir: text(data, "data_dir")?.into(),
            backup_dir: text(data, "backup_dir")?.into(),
            config: text(data, "config")?.into(),
            forced_root: text(data, "forced_root")?,
            demo: data.get("demo")?.as_bool()?,
            admin_default: text(data, "admin_default")?,
            places: Places {
                dir: text(dist, "dir")?.into(),
                integrated: text(dist, "integrated").filter(|t| !t.is_empty()).map(PathBuf::from),
                integrated_where: text(dist, "where")?,
                app_id: text(dist, "app_id")?,
                display_name: text(dist, "display_name")?,
                version: text(dist, "version")?,
                node: text(dist, "node")?,
                pid: dist.get("pid")?.as_u64()?,
            },
        })
    }
}

/// 画面の要求1件
pub struct Ask<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// 開いたあとの問い合わせの値(名前, 値)
    pub query: &'a [(String, String)],
    /// 本文(JSON の辞書でなければ空)
    pub body: Map<String, J>,
}

pub struct Business {
    demo: bool,
    conf: Conf,
    pub settings: Arc<Settings>,
    admin: Arc<Admin>,
    distribution: Distribution,
    pub list: Arc<List>,
    pub out: Arc<Out>,
    /// 設定が変わったことを Python に知らせる
    follow: Box<dyn Fn(J) + Send + Sync>,
}

type Answer = Result<J, Refusal>;

impl Business {
    pub fn new(boot: Boot, out: Out, tell: Box<dyn Tell>, follow: impl Fn(J) + Send + Sync + 'static) -> Self {
        let out = Arc::new(out);
        let conf = conf::load(&boot.config);
        let settings = Arc::new(Settings::open(boot.data_dir.clone(), boot.backup_dir, &conf.root_folder, &boot.forced_root, out.clone()));
        let admin = Arc::new(Admin { settings: settings.clone(), default: boot.admin_default, out: out.clone() });
        let distribution = Distribution { at: boot.places, settings: settings.clone(), admin: admin.clone(), out: out.clone() };
        let list = List::new(conf.clone(), settings.clone(), boot.data_dir.join("inventory_cache.json"), out.clone(), tell);
        Self { demo: boot.demo, conf, settings, admin, distribution, list, out, follow: Box::new(follow) }
    }

    /// 起動の仕事。**配布設定が先**(点検表フォルダが入っているので、読む前に探すと既定の場所を見る)
    pub fn start(&self) -> Result<(), Refusal> {
        if !self.demo {
            self.distribution.apply_on_start()?;
        }
        self.told();
        self.list.load_cache();
        self.list.start("起動時", false);
        Ok(())
    }

    /// いまの設定を Python に渡す
    fn told(&self) {
        (self.follow)(json!({"values": self.settings.values(), "load_error": self.settings.load_error()}));
    }

    fn state(&self, extra: J) -> J {
        let mut out = json!({
            "ok": true, "settings": self.settings.to_dict(), "demo": self.demo,
            "admin": {"custom": self.admin.is_custom(), "min_length": MIN_LENGTH},
            "distribution": self.distribution.summary(), "settings_error": self.settings.load_error(),
        });
        if let (Some(o), J::Object(more)) = (out.as_object_mut(), extra) {
            o.extend(more);
        }
        out
    }

    /// 前のフォルダの一覧を捨てて、いまのフォルダで調べ直す
    fn rescan(&self, reason: &str) {
        self.list.clear();
        self.list.start(reason, true);
    }

    /// ここで答える要求か
    pub fn owns(method: &str, path: &str) -> bool {
        matches!((method, path),
            ("GET", "/api/inventory" | "/api/inventory/status" | "/api/settings" | "/api/fs/list")
            | ("POST", "/api/inventory/refresh" | "/api/settings" | "/api/settings/admin-password"
               | "/api/settings/distribution/export" | "/api/settings/distribution/reapply" | "/api/settings/distribution/remove"))
    }

    pub fn answer(&self, ask: &Ask) -> Answer {
        let done = self.route(ask);
        // 断ったときも渡す(途中まで変わっていること、設定を読めるようになったことがある)
        if ask.method == "POST" && ask.path.starts_with("/api/settings") {
            self.told();
        }
        done
    }

    fn route(&self, ask: &Ask) -> Answer {
        let body = &ask.body;
        let query = |key: &str| ask.query.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str());
        let word = |key: &str| body.get(key).map_or_else(String::new, py_str);
        match ask.path {
            "/api/inventory" => {
                let wait = py_float(query("wait")).unwrap_or(0.0);
                // 一覧を出せるなら待たない(前回の控え・再読込の途中)
                if wait > 0.0 && self.list.inventory().is_none() {
                    self.list.wait(Duration::from_secs_f64(wait.min(10.0)));
                }
                let inventory = self.list.inventory();
                Ok(json!({"ok": true, "scan": self.list.status(), "settings": self.settings.to_dict(),
                          "inventory": inventory.map(|i| i.to_dict())}))
            }
            "/api/inventory/refresh" => {
                let started = self.list.start("画面の再読込", false);
                Ok(json!({"ok": true, "started": started, "scan": self.list.status()}))
            }
            "/api/inventory/status" => Ok(json!({"ok": true, "scan": self.list.status()})),
            "/api/fs/list" => {
                let path = Some(query("path").to_string()).filter(|p| !p.is_empty()).unwrap_or_else(|| self.settings.effective_root());
                Ok(browse::list(&path, &self.conf.extensions))
            }
            "/api/settings" if ask.method == "GET" => Ok(self.state(json!({}))),
            "/api/settings" => self.update(body),
            "/api/settings/admin-password" => {
                let reset = truthy(body.get("reset"));
                let message = if reset {
                    self.admin.reset(&word("current"))?
                } else {
                    self.admin.change(&word("current"), &word("new"), &word("confirm"), &salt())?
                };
                self.out.event("settings.admin_password", "info", json!({"action": if reset { "既定に戻した" } else { "変えた" }}));
                Ok(self.state(json!({"message": message})))
            }
            "/api/settings/distribution/export" => {
                let items = body.get("items").and_then(J::as_array)
                    .and_then(|a| a.iter().map(|x| x.as_str().map(String::from)).collect::<Option<Vec<_>>>())
                    .ok_or_else(|| Refusal::new(400, "bad_input", "入れる項目の形が違います。"))?;
                let done = self.distribution.export(&word("password"), &items)?;
                self.distributed(done, "書き出し", body)
            }
            "/api/settings/distribution/remove" => {
                let done = self.distribution.remove(&word("password"))?;
                self.distributed(done, "削除", body)
            }
            "/api/settings/distribution/reapply" => {
                let done = self.distribution.reapply(&word("password"))?;
                self.distributed(done, "", body)
            }
            _ => Err(Refusal::new(404, "not_found", "ページが見つかりません")),
        }
    }

    fn distributed(&self, done: Done, action: &str, body: &Map<String, J>) -> Answer {
        if !action.is_empty() {
            self.out.event("settings.distribution", "info", json!({"action": action, "items": body.get("items")}));
        }
        let rescan = done.root_changed && !self.demo;
        if rescan {
            self.rescan("配布設定の読み込み");
        }
        Ok(self.state(json!({"message": done.message, "rescan": rescan})))
    }

    fn update(&self, body: &Map<String, J>) -> Answer {
        let before = self.settings.effective_root();
        let reset = truthy(body.get("reset_root_folder"));
        let given = body.get("root_folder");
        let rescan = reset || given.is_some();
        if rescan && self.demo {
            return Err(Refusal::new(422, "DEMO_MODE", "模擬モードでは点検表フォルダを変更できません。"));
        }
        if reset {
            self.settings.set_root(None)?;
        } else if let Some(given) = given {
            let folder = text_or_empty(Some(given));
            let folder = strip(&folder).trim_matches('"');
            if folder.is_empty() {
                return Err(Refusal::new(400, "EMPTY_FOLDER", "点検表フォルダを入力してください。"));
            }
            if !Path::new(&normpath(folder)).is_dir() {
                return Err(Refusal::new(422, "FOLDER_NOT_FOUND", "指定されたフォルダが見つかりません。パスを確認してください。").detail(folder));
            }
            self.settings.set_root(Some(folder))?;
        }
        if let Some(theme) = body.get("theme") {
            let theme = text_or_empty(Some(theme));
            if !THEMES.contains(&theme.as_str()) && theme != "default" {
                return Err(Refusal::new(400, "BAD_THEME", "画面の明るさは ライト・ダーク・既定 から選んでください。").detail(theme));
            }
            self.settings.set_theme(&theme)?;
        } else if let Some(dark) = body.get("dark_mode") {
            // 前の版の画面(入れ替えの前から開いていたタブ)から
            self.settings.set_theme(if truthy(Some(dark)) { "dark" } else { "light" })?;
        }
        if rescan {
            self.out.event("settings.folder", "info", json!({"before": before, "after": self.settings.effective_root()}));
            self.rescan("フォルダ設定の変更");
        }
        Ok(self.state(json!({"rescan": rescan})))
    }

    /// ログの保存先・保存日数(確かめるのは、ログを書いている Python)
    pub fn save_logs(&self, updates: Values) -> Result<(), Refusal> {
        let done = self.settings.put_many(updates);
        self.told();
        done
    }
}

/// 毎回ちがう16バイト
fn salt() -> [u8; SALT_BYTES] {
    let mut out = [0; SALT_BYTES];
    for b in &mut out {
        *b = out::random_below(256) as u8;
    }
    out
}
