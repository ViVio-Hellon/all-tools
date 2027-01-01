//! 点検表(`tools/inspection`)の業務の Rust 版。台帳の 点1(探す・一覧・設定・配布設定)と
//! 点2(プレビュー・印刷)。
//!
//! 画面の要求のうち [`Business::answer`] が答えるものは、exe が Python に渡さずにここで答える。
//! 設定のファイル・一覧・Excel と Word の持ち主はこちらだけ。Python(画面の部品・ログ)へは、
//! 変わるたびに写しを渡す

pub mod browse;
pub mod cache;
pub mod conf;
pub mod demo;
pub mod desk;
pub mod diary;
pub mod distribution;
pub mod list;
pub mod office;
pub mod out;
pub mod picture;
pub mod preview;
pub mod printing;
pub mod proc;
pub mod scan;
pub mod settings;
pub mod words;
pub mod worker;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::{json, Map, Value as J};

use conf::{text_or_empty, truthy, Conf};
use distribution::{Distribution, Done, Places};
use list::{List, Tell};
use office::Office;
use out::{Out, Refusal};
use preview::Preview;
use printing::Printing;
use proc::Registry;
use settings::{Admin, Settings, Values, THEMES};
use worker::Machine;

use crate::admin_password::{salt, MIN_LENGTH};
use crate::pyjson::py_str;
use crate::pynum::{py_float, strip};
use crate::pypath::normpath;

/// 始めるときに Python から受け取るもの
#[derive(Debug, Clone, Default)]
pub struct Boot {
    pub data_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub config: PathBuf,
    /// Excel・Word を動かす処理プログラム(`excel_worker.vbs`)
    pub worker: PathBuf,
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
            cache_dir: text(data, "cache_dir")?.into(),
            runtime_dir: text(data, "runtime_dir")?.into(),
            config: text(data, "config")?.into(),
            worker: text(data, "worker")?.into(),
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
    /// 画面の番号
    pub screen: &'a str,
    /// 本文(JSON の辞書でなければ空)
    pub body: Map<String, J>,
}

/// Excel と印刷(互いに知らせ合うので、弱いつながりで持つ)
type Parts = Option<(Weak<Office>, Weak<Printing>)>;

/// 答え
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Json(u16, J),
    /// 絵・PDF。`name` は PDF 表示の題に出る名前
    File { data: Vec<u8>, mime: String, name: Option<String> },
}

pub struct Business {
    demo: bool,
    conf: Conf,
    pub settings: Arc<Settings>,
    admin: Arc<Admin>,
    distribution: Distribution,
    pub list: Arc<List>,
    pub out: Arc<Out>,
    office: Arc<Office>,
    preview: Preview,
    printing: Arc<Printing>,
    registry: Arc<Registry>,
    /// 閉じ始めた(もう Excel を起こさない)
    closed: AtomicBool,
    /// 変わったことを Python に知らせる
    follow: Arc<dyn Fn(J) + Send + Sync>,
}

type Answer = Result<J, Refusal>;

impl Business {
    pub fn new(boot: Boot, out: Out, tell: Box<dyn Tell>, follow: impl Fn(J) + Send + Sync + 'static) -> Self {
        let command = vec![cscript(), "//nologo".into(), "//E:vbscript".into(), boot.worker.display().to_string(), "session".into()];
        Self::with_worker(boot, command, out, tell, follow)
    }

    /// `command` は処理プログラムを起こす命令(試験では、Excel の代わりをするものに替える)
    pub fn with_worker(boot: Boot, command: Vec<String>, out: Out, tell: Box<dyn Tell>, follow: impl Fn(J) + Send + Sync + 'static) -> Self {
        let out = Arc::new(out);
        let mut conf = conf::load(&boot.config);
        if boot.demo {
            conf.office.backend = "dummy".into();
        }
        let settings = Arc::new(Settings::open(boot.data_dir.clone(), boot.backup_dir, &conf.root_folder, &boot.forced_root, out.clone()));
        let admin = Arc::new(Admin { settings: settings.clone(), default: boot.admin_default, out: out.clone() });
        let distribution = Distribution { at: boot.places, settings: settings.clone(), admin: admin.clone(), out: out.clone() };
        let list = List::new(conf.clone(), settings.clone(), boot.data_dir.join("inventory_cache.json"), out.clone(), tell);

        let dummy = conf.office.backend == "dummy" || (conf.office.backend == "auto" && !cfg!(windows));
        let registry = Arc::new(Registry::new(boot.runtime_dir.join("tracked_processes.json"), out.clone()));
        let machine = (!dummy).then(|| Machine::new(conf.office.clone(), command, boot.worker, registry.clone(), out.clone(), proc::default_printer));
        // 使っている処理と印刷の進みは、変わるたびに Python へ(終わってよいかの確かめ・動作確認の口が見る)
        let follow: Arc<dyn Fn(J) + Send + Sync> = Arc::new(follow);
        let parts: Arc<Mutex<Parts>> = Arc::default();
        let changed = {
            let (parts, follow, registry) = (parts.clone(), follow.clone(), registry.clone());
            move || {
                // 順番を入れ替えて渡さないように、見てから渡すまでを1つずつ
                let held = parts.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((office, printing)) = held.as_ref().and_then(|(o, p)| Some((o.upgrade()?, p.upgrade()?))) {
                    follow(json!({"office": office_note(&office, &printing, &registry)}));
                }
            }
        };
        let office = Arc::new(Office::new(machine, changed.clone()));
        let preview = Preview::new(conf.office.clone(), office.clone(), cache::Cache::new(boot.cache_dir), out.clone());
        let printing = Printing::new(conf.max_copies, office.clone(), proc::default_printer, out.clone(), changed);
        *parts.lock().unwrap() = Some((Arc::downgrade(&office), Arc::downgrade(&printing)));
        Self { demo: boot.demo, conf, settings, admin, distribution, list, out, office, preview, printing, registry,
               closed: AtomicBool::new(false), follow }
    }

    /// 起動の仕事。**配布設定が先**(点検表フォルダが入っているので、読む前に探すと既定の場所を見る)
    pub fn start(&self) -> Result<(), Refusal> {
        let left = self.registry.cleanup("起動時の確認(前回の残留)");
        if left > 0 {
            self.out.warn("app", format!("前回残っていた Excel 関連プロセスを {left} 件終了しました"));
            self.out.event("cleanup", "info", json!({
                "leftovers": left, "message": "前回残っていた Excel 関連プロセスを終了しました(前回は正しく終われていない)"}));
        }
        let old = self.preview.cache.prune();
        if old > 0 {
            self.out.info("app", format!("古いプレビュー画像を {old} 件削除しました"));
        }
        self.out.info("app.excel", format!("Excel連携方式: {}", self.office.backend()));
        (self.follow)(json!({"office": office_note(&self.office, &self.printing, &self.registry)}));
        if !self.demo {
            self.distribution.apply_on_start()?;
        }
        self.told();
        self.list.load_cache();
        self.list.start("起動時", false);
        Ok(())
    }

    /// 終わるとき。印刷はいまの1件が終わったところで止め、Excel を閉じて、残ったものを片付ける。
    /// **印刷・Excel の後始末を待つのは、それぞれ `limit` まで。** 2回呼んでもよい
    pub fn close(&self, reason: &str, limit: Duration) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.printing.is_busy() {
            self.out.warn("app", "終了時に印刷中のため、いまの1件が終わったところで中止します");
            let _ = self.printing.cancel();
            self.printing.wait_idle(limit);
        }
        self.office.shutdown(&format!("アプリの終了({reason})"), limit.min(Duration::from_secs(30)));
        let left = self.registry.cleanup(&format!("アプリ終了時({reason})"));
        if left > 0 {
            self.out.warn("app", format!("終了時に Excel 関連プロセスを {left} 件終了しました"));
        }
    }

    /// いまの設定を Python に渡す
    fn told(&self) {
        (self.follow)(json!({"settings": {"values": self.settings.values(), "load_error": self.settings.load_error()}}));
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
        (method == "GET" && file_key(path).is_some()) || matches!((method, path),
            ("GET", "/api/inventory" | "/api/inventory/status" | "/api/settings" | "/api/fs/list"
             | "/api/print/status" | "/api/printer")
            | ("POST", "/api/inventory/refresh" | "/api/settings" | "/api/settings/admin-password"
               | "/api/preview" | "/api/excel/warm" | "/api/print" | "/api/print/cancel"
               | "/api/settings/distribution/export" | "/api/settings/distribution/reapply" | "/api/settings/distribution/remove"))
    }

    pub fn answer(&self, ask: &Ask) -> Result<Reply, Refusal> {
        if let Some(done) = self.office_route(ask) {
            return done;
        }
        let done = self.route(ask);
        // 断ったときも渡す(途中まで変わっていること、設定を読めるようになったことがある)
        if ask.method == "POST" && ask.path.starts_with("/api/settings") {
            self.told();
        }
        done.map(|v| Reply::Json(200, v))
    }

    /// プレビュー・印刷の口。違う口なら None
    fn office_route(&self, ask: &Ask) -> Option<Result<Reply, Refusal>> {
        if let Some((pdf, key)) = file_key(ask.path) {
            return Some(if pdf {
                self.preview.pdf(key).map(|(data, name)| Reply::File { data, mime: cache::PDF.into(), name: Some(name) })
            } else {
                self.preview.image(key).map(|(data, mime)| Reply::File { data, mime, name: None })
            });
        }
        if self.closed.load(Ordering::SeqCst) && matches!(ask.path, "/api/preview" | "/api/print" | "/api/excel/warm") {
            return Some(Err(Refusal::new(503, "stopping", "点検表は終わるところです。")));
        }
        let body = &ask.body;
        let inventory = || self.list.inventory();
        let job = |status: u16, done: Answer| done.map(|j| Reply::Json(status, json!({"ok": true, "job": j})));
        Some(match ask.path {
            "/api/preview" => {
                let id = text_or_empty(body.get("id"));
                let id = strip(&id);
                if id.is_empty() {
                    return Some(Err(Refusal::new(400, "NO_ITEM", "プレビューする点検表を選んでください。")));
                }
                let inventory = inventory();
                self.preview.get(inventory.as_ref().and_then(|i| i.find(id)), truthy(body.get("force")), ask.screen, truthy(body.get("image")))
                    .map(|v| Reply::Json(200, v))
            }
            "/api/excel/warm" => Ok(Reply::Json(202, json!({"ok": true, "started": self.office.warm_up()}))),
            "/api/print" => match body.get("ids") {
                Some(J::Array(ids)) => job(202, self.printing.start(ids, body.get("copies").unwrap_or(&json!(1)), inventory().as_deref(), ask.screen)),
                _ => Err(Refusal::new(400, "BAD_REQUEST", "印刷する点検表の指定が正しくありません。")),
            },
            "/api/print/status" => job(200, Ok(self.printing.status())),
            "/api/print/cancel" => job(200, self.printing.cancel()),
            "/api/printer" => Ok(Reply::Json(200, json!({"ok": true, "printer": proc::default_printer()}))),
            _ => return None,
        })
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

    /// いま終わると困るもの
    pub fn busy_labels(&self) -> Vec<String> {
        let labels = self.printing_labels();
        if labels.is_empty() && self.office.activity() == Some("preview") { vec!["プレビューの作成".into()] } else { labels }
    }

    pub fn printing_labels(&self) -> Vec<String> {
        if self.printing.is_busy() { vec!["印刷".into()] } else { vec![] }
    }

    pub fn printing_status(&self) -> J {
        self.printing.status()
    }

    /// 画面の帯に出す、いま動いているもの
    pub fn running_note(&self) -> J {
        let s = self.printing.status();
        if s["active"] == true {
            return json!({"label": "印刷", "message": s["message"], "current": s.get("current_index").unwrap_or(&json!(0)), "total": s.get("total").unwrap_or(&json!(0))});
        }
        if self.office.activity() == Some("preview") {
            return json!({"label": "プレビュー", "message": "プレビューを作成しています", "current": 0, "total": 0});
        }
        let scan = self.list.status();
        if scan["state"] == "scanning" {
            return json!({"label": "フォルダ検索", "message": format!("{} 件確認済み", scan["scanned"]), "current": 0, "total": 0});
        }
        J::Null
    }

    pub fn excel(&self) -> &'static str {
        self.office.backend()
    }

    pub fn office_state(&self) -> J {
        json!({"backend": self.office.backend(), "activity": self.office.activity(), "tracked_processes": self.registry.entries()})
    }

    pub fn max_copies(&self) -> u32 {
        self.conf.max_copies
    }

    /// ログの保存先・保存日数
    pub fn save_logs(&self, updates: Values) -> Result<(), Refusal> {
        let done = self.settings.put_many(updates);
        self.told();
        done
    }
}

/// Python に渡す、いまの Excel と印刷
fn office_note(office: &Office, printing: &Printing, registry: &Registry) -> J {
    json!({"backend": office.backend(), "activity": office.activity(), "printing": printing.status(), "busy": printing.is_busy(),
           "tracked": registry.entries()})
}

/// `/api/preview/image/<鍵>` `/api/preview/pdf/<鍵>` → (PDF か, 鍵)
fn file_key(path: &str) -> Option<(bool, &str)> {
    let rest = path.strip_prefix("/api/preview/")?;
    let (pdf, key) = rest.strip_prefix("pdf/").map(|k| (true, k)).or_else(|| rest.strip_prefix("image/").map(|k| (false, k)))?;
    (!key.is_empty() && !key.contains('/')).then_some((pdf, key))
}

/// `cscript.exe` の場所
fn cscript() -> String {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let at = Path::new(&root).join("System32").join("cscript.exe");
    if at.is_file() { at } else { proc::which("cscript.exe").unwrap_or(at) }.display().to_string()
}
