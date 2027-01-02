//! 点検表の配布設定(1台で決めた設定を、ほかのラインで使う)。元: `app/services/distribution.py`。
//!
//! 端末にすでにある値は読まない。配布設定から入れた値のままなら、配り直した新しい値に替える

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Local;
use serde_json::{json, Map, Value as J};

use super::out::Out;
use super::out::Refusal;
use super::settings::{Admin, Settings, Values};
use crate::admin_password;
use crate::log::Level;
use crate::pyjson::{dumps_indent, py_eq, py_str};
use crate::pynum::strip;
use crate::pyos::{self, error_text, os_text};
use crate::pypath::confirmed_missing;

const NAME: &str = "app.distribution";
const SETTINGS_NAME: &str = "設定.json";
const README_NAME: &str = "はじめに読む.txt";
const KEY_APPLIED: &str = "distribution_applied";
/// 配布設定から入れた値の覚え(この端末で決めた値と見分ける)
const KEY_FROM_DIST: &str = "distribution_values";

/// (鍵, 画面の名前, 既定で入れるか)
const ITEMS: [(&str, &str, bool); 5] = [
    ("root_folder", "点検表フォルダ", true),
    (admin_password::KEY, "管理者パスワード", true),
    ("theme_choice", "表示(ダーク/ライト)", false),
    ("log_dir", "ログの保存先", true),
    ("log_keep_days", "ログの保存日数", true),
];

fn label(key: &str) -> Option<&'static str> {
    ITEMS.iter().find(|(k, ..)| *k == key).map(|(_, l, _)| *l)
}

fn fits(key: &str, value: &J) -> bool {
    match key {
        "root_folder" | "log_dir" => value.as_str().is_some_and(|s| !strip(s).is_empty()),
        "theme_choice" => matches!(value.as_str(), Some("light" | "dark")),
        "log_keep_days" => value.as_i64().is_some_and(|n| (7..=3650).contains(&n)),
        // 撹拌した値の形だけ
        _ => value.as_str().is_some_and(|s| s.starts_with("pbkdf2$") && s.matches('$').count() == 3),
    }
}

/// 画面と「はじめに読む」に出す形。**パスワードの値は出さない**
fn show(key: &str, value: &J) -> String {
    match key {
        admin_password::KEY => "(設定済み)".into(),
        "theme_choice" => if value == "dark" { "ダーク" } else { "ライト" }.into(),
        "log_keep_days" => format!("{} 日", py_str(value)),
        _ => match value {
            J::Bool(b) => if *b { "する" } else { "しない" }.into(),
            v => Some(py_str(v)).filter(|t| !t.is_empty()).unwrap_or_else(|| "(既定)".into()),
        },
    }
}

/// 作った時刻を比べられる形に(数字だけ14桁)
fn stamp(text: &str) -> String {
    let digits: String = text.chars().filter(|c| c.is_numeric()).collect();
    if digits.chars().count() < 8 {
        return String::new();
    }
    let head: String = digits.chars().take(14).collect();
    format!("{head:0<14}")
}

fn now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

#[derive(Debug, Clone)]
struct Bundle {
    settings: Values,
    created_at: String,
    created_on: String,
    created_version: String,
    /// 大設定がまとめたファイルから読んだ
    integrated: bool,
    file: String,
}

/// 書き出し・読み込みの結果
#[derive(Debug, Default)]
pub struct Done {
    pub message: String,
    pub root_changed: bool,
    pub applied: Vec<&'static str>,
    kept: Vec<&'static str>,
}

/// 置き場所と、書き出すときに添えるもの(Python から受け取る)
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub dir: PathBuf,
    /// 大設定がまとめたファイル(一式の中でなければ無い)
    pub integrated: Option<PathBuf>,
    /// 書き出したあとの、置き場所と配り方の一言(一式の中でなければ空)
    pub integrated_where: String,
    pub app_id: String,
    pub display_name: String,
    pub version: String,
    pub node: String,
    pub pid: u64,
}

pub struct Distribution {
    pub at: Places,
    pub settings: Arc<Settings>,
    pub admin: Arc<Admin>,
    pub out: Arc<Out>,
}

fn failed(why: String) -> Refusal {
    Refusal::new(500, "failed", why)
}

impl Distribution {
    /// 中身。無ければ `None`、読めなければ理由
    fn parse(&self, path: &Path, whose: &str) -> Result<Option<J>, String> {
        let warn = |why: &str| self.out.warn(NAME, format!("{whose}を読めませんでした(読み込みません): {why}"));
        match std::fs::read_to_string(path) {
            Ok(t) => crate::pyjson_read::loads(crate::pyjson_read::without_bom(&t)).map(Some).map_err(|e| {
                warn(&e);
                format!("{}: {e}", path.display())
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if confirmed_missing(path) {
                    return Ok(None);
                }
                let why = crate::pyos::open_text(&e, path);
                self.out.warn(NAME, format!("配布設定のフォルダに届きません(読み込みません): {why}"));
                Err(format!("{}: 届きません({why})", path.display()))
            }
            Err(e) => {
                let why = crate::pyos::open_text(&e, path);
                warn(&why);
                Err(format!("{}: {why}", path.display()))
            }
        }
    }

    /// 置いてある配布設定。両方あるときは、作った時刻が新しいほうを丸ごと使う(同じなら自分のフォルダ)。
    /// **片方を読めないときは、どちらも使わない**
    fn read(&self) -> Result<Option<Bundle>, String> {
        let path = self.at.dir.join(SETTINGS_NAME);
        let own = self.parse(&path, "配布設定").map(|d| d.and_then(|d| self.bundle(&d, &path, false)));
        let whole = match &self.at.integrated {
            None => Ok(None),
            Some(p) => self.parse(p, "日報複合ツールの配布設定").map(|d| {
                d.as_ref().and_then(|d| d.get("tools")?.get("inspection").filter(|v| !v.is_null())).and_then(|e| self.bundle(e, p, true))
            }),
        };
        // 理由は、あとで読んだ方のものを出す(Python と同じ)
        let (own, whole) = match (own, whole) {
            (_, Err(e)) | (Err(e), _) => return Err(e),
            (Ok(a), Ok(b)) => (a, b),
        };
        Ok(match (own, whole) {
            (own, None) => own,
            (Some(a), Some(b)) if stamp(&a.created_at) >= stamp(&b.created_at) => Some(a),
            (_, whole) => whole,
        })
    }

    fn bundle(&self, data: &J, path: &Path, integrated: bool) -> Option<Bundle> {
        if !data.is_object() || !data.get("format").is_some_and(|f| py_eq(f, &1.into())) {
            self.out.warn(NAME, format!("配布設定の形が違うため読みません: {}", path.display()));
            return None;
        }
        if let Some(id) = data.get("app_id").filter(|v| !v.is_null() && *v != &J::from(self.at.app_id.as_str())) {
            self.out.warn(NAME, format!("ほかの道具の配布設定なので読みません: {}", py_str(id)));
            return None;
        }
        let mut raw = data.get("settings").and_then(J::as_object).cloned().unwrap_or_default();
        // 前の版の明暗(真偽)。ダークだけ「選んだ」に数える
        if raw.shift_remove("dark_mode") == Some(J::Bool(true)) && !raw.contains_key("theme_choice") {
            raw.insert("theme_choice".into(), "dark".into());
        }
        let settings: Values = raw.into_iter().filter(|(k, v)| label(k).is_some() && fits(k, v)).collect();
        let text = |k: &str| data.get(k).map_or_else(String::new, py_str);
        (!settings.is_empty()).then(|| Bundle {
            settings,
            created_at: text("created_at"),
            created_on: text("created_on"),
            created_version: text("app_version"),
            integrated,
            file: path.display().to_string(),
        })
    }

    /// 設定の画面に出す、配布設定のいま
    pub fn summary(&self) -> J {
        let (found, error) = match self.read() {
            Ok(b) => (b, String::new()),
            Err(e) => (None, e),
        };
        let current = self.settings.values();
        let items: Vec<J> = ITEMS.iter().map(|(k, l, default)| {
            let mine = current.get(*k);
            json!({"key": k, "label": l, "default": default, "set": mine.is_some(),
                   "current": mine.map_or_else(|| "(既定のまま)".into(), |v| show(k, v))})
        }).collect();
        let applied = current.get(KEY_APPLIED).and_then(|a| a.get("at")).cloned().unwrap_or_else(|| "".into());
        let mut out = json!({"exists": found.is_some(), "path": self.at.dir.display().to_string(), "items": items,
                             "applied_at": applied, "contents": [], "created_at": "", "created_on": "", "created_version": "",
                             "integrated": false, "source": "", "read_error": error});
        if let Some(b) = found {
            out["contents"] = b.settings.iter().map(|(k, v)| json!({"label": label(k), "value": show(k, v)})).collect();
            out["created_at"] = b.created_at.into();
            out["created_on"] = b.created_on.into();
            out["created_version"] = b.created_version.into();
            out["integrated"] = b.integrated.into();
            out["source"] = b.file.into();
        }
        out
    }

    fn need_password(&self, password: &str, what: &str) -> Result<(), Refusal> {
        if self.admin.verify(password)? {
            return Ok(());
        }
        Err(Refusal::new(403, "need_password", format!("配布設定を{what}には管理者パスワードが要ります。")))
    }

    fn settings_readable(&self) -> Result<(), Refusal> {
        self.settings.ensure_readable().map_err(|r| {
            let why = r.detail.unwrap_or_default();
            self.out.warn(NAME, format!("この端末の設定ファイルを読めないため、配布設定を扱いません: {why}"));
            failed(format!("この端末の設定ファイルを読めないため、配布設定を扱いませんでした({why})。"))
        })
    }

    fn mark_applied(&self, created_at: &str) -> Result<(), Refusal> {
        self.settings.put(KEY_APPLIED, json!({"at": now(), "created_at": created_at}))
    }

    /// この端末のいまの設定を書き出す(前の中身は置き換える)
    pub fn export(&self, password: &str, items: &[String]) -> Result<Done, Refusal> {
        self.need_password(password, "書き出す")?;
        self.write(items)
    }

    /// 大設定の「まとめて書き出す」(パスワードは大設定が確かめた)。はじめから選んである項目を書く
    pub fn export_usual(&self) -> Result<Done, Refusal> {
        self.write(&ITEMS.iter().filter(|i| i.2).map(|i| i.0.to_string()).collect::<Vec<_>>())
    }

    fn write(&self, items: &[String]) -> Result<Done, Refusal> {
        let unknown: Vec<&str> = items.iter().filter(|k| label(k).is_none()).map(String::as_str).collect();
        if !unknown.is_empty() {
            return Err(Refusal::new(400, "bad_input", format!("知らない項目です: {}", unknown.join(", "))));
        }
        if items.is_empty() {
            return Err(Refusal::new(400, "bad_input", "入れる項目を1つ以上選んでください。"));
        }
        self.settings_readable()?;
        let current = self.settings.values();
        let settings: Values = items.iter().filter_map(|k| Some((k.clone(), current.get(k).filter(|v| fits(k, v))?.clone()))).collect();
        let defaults: Vec<&str> = items.iter().filter(|k| !settings.contains_key(*k)).filter_map(|k| label(k)).collect();
        if settings.is_empty() {
            return Err(Refusal::new(400, "nothing", format!("書き出せる設定がありません({} はこの端末で変えていないため既定のままです)。", defaults.join("・"))));
        }
        let created = now();
        let labels: Map<String, J> = settings.keys().map(|k| (k.clone(), label(k).into())).collect();
        let meta = json!({"format": 1, "app_id": self.at.app_id, "app_version": self.at.version, "created_at": created,
                          "created_on": self.at.node, "labels": labels, "settings": settings});
        let name = pyos::file_name(&self.at.dir);
        // 作ってから入れ替える(半分だけ新しい配布設定を残さない)。作業用の名前は PC ごとに分ける
        let staging = self.at.dir.with_file_name(format!("{name}.作成中-{}-{}", self.at.node, self.at.pid));
        let build = || -> Result<(), String> {
            let say = |p: &Path| { let p = p.to_path_buf(); move |e: io::Error| error_text(&e, &p) };
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).map_err(say(&staging))?;
            let file = staging.join(SETTINGS_NAME);
            std::fs::write(&file, os_text(&dumps_indent(&meta, 2))).map_err(say(&file))?;
            let file = staging.join(README_NAME);
            std::fs::write(&file, format!("\u{feff}{}", self.readme(&created, &settings))).map_err(say(&file))?;
            if self.at.dir.exists() {
                std::fs::remove_dir_all(&self.at.dir).map_err(say(&self.at.dir))?;
            }
            std::fs::rename(&staging, &self.at.dir).map_err(say(&staging))
        };
        if let Err(why) = build() {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(failed(format!("{} に書けませんでした: {why}(ほかのPCが読み込んでいる最中なら、少し待ってもう一度押してください)", self.at.dir.display())));
        }
        self.mark_applied(&created)?;
        let names: Vec<&str> = settings.keys().filter_map(|k| label(k)).collect();
        let place = if self.at.integrated_where.is_empty() {
            format!("アプリのフォルダの直下の「{name}」に入っています({})。", self.at.dir.display())
        } else {
            self.at.integrated_where.clone()
        };
        let mut message = format!("配布設定を書き出しました({}項目: {})。{place}各ラインは次に起動したときに読み込みます。", names.len(), names.join("・"));
        if !defaults.is_empty() {
            message += &format!(" 既定のままなので入れていないもの(配った先も既定で動きます): {}。", defaults.join("・"));
        }
        self.out.info(NAME, format!("配布設定を書き出しました: {}", names.join(", ")));
        Ok(Done { message, applied: names, ..Done::default() })
    }

    fn readme(&self, created: &str, settings: &Values) -> String {
        let mut lines = vec![
            format!("{} 配布設定", self.at.display_name),
            String::new(),
            format!("作成: {created}({}・VER{})", self.at.node, self.at.version),
            String::new(),
            "このフォルダに入っているもの".into(),
        ];
        lines.extend(settings.iter().map(|(k, v)| format!("  {}: {}", label(k).unwrap_or(k), show(k, v))));
        lines.extend(["", "配った先で起きること", "  起動したときにこのフォルダを読み込みます。",
            "  その端末にすでにある設定は、読み込みません(上書きしない)。",
            "  揃えたいときは、設定の「配布設定」タブ →「配布設定を読み込み直す」。", "",
            "このフォルダを消すと、以後は読み込まれません(各端末の設定はそのまま残ります)。", ""].map(String::from));
        lines.join("\r\n")
    }

    pub fn remove(&self, password: &str) -> Result<Done, Refusal> {
        self.need_password(password, "消す")?;
        if self.at.dir.exists() {
            std::fs::remove_dir_all(&self.at.dir).map_err(|e| failed(format!("消せませんでした: {}", error_text(&e, &self.at.dir))))?;
        }
        self.out.info(NAME, "配布設定を消しました");
        Ok(Done { message: "配布設定を消しました。この端末の設定はそのままです。".into(), ..Done::default() })
    }

    fn apply(&self, bundle: &Bundle, overwrite: bool) -> Result<Done, Refusal> {
        self.settings_readable()?;
        let mut done = Done::default();
        let current = self.settings.values();
        let came = current.get(KEY_FROM_DIST).and_then(J::as_object).cloned().unwrap_or_default();
        let same = |a: Option<&J>, b: &J| a.is_some_and(|a| py_eq(a, b));
        let mut updates = Values::new();
        for (key, value) in &bundle.settings {
            let name = label(key).unwrap_or_default();
            if let Some(mine) = current.get(key).filter(|_| !overwrite) {
                if py_eq(mine, value) {
                    continue;
                }
                if !same(came.get(key), mine) {
                    done.kept.push(name); // この端末で決めた値
                    continue;
                }
            }
            if !same(current.get(key), value) {
                updates.insert(key.clone(), value.clone());
            }
            done.applied.push(name);
        }
        let changed: Vec<&str> = updates.keys().filter_map(|k| label(k)).collect();
        done.root_changed = updates.contains_key("root_folder");
        // 配布設定から書いた値を覚えておく(この端末で直した値は外す)
        let last = |k: &str| updates.get(k).or_else(|| current.get(k));
        let mut remembered: Values = came.iter().filter(|(k, v)| same(last(k), v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        remembered.extend(updates.clone());
        if !py_eq(&J::Object(remembered.clone()), &J::Object(came)) {
            updates.insert(KEY_FROM_DIST.into(), remembered.into());
        }
        if !updates.is_empty() {
            self.settings.put_many(updates)?;
        }
        if !changed.is_empty() {
            self.out.event("settings.distribution", "info", json!({"action": "読み込み", "overwrite": overwrite, "changed": changed,
                "kept": if done.kept.is_empty() { J::Null } else { json!(done.kept) }, "created_at": bundle.created_at}));
        }
        if !done.applied.is_empty() {
            self.mark_applied(&bundle.created_at)?;
        }
        Ok(done)
    }

    /// 起動時。その端末に無いものだけ読む(読めなければ次の起動で読み直す)
    pub fn apply_on_start(&self) -> Result<(), Refusal> {
        let Ok(Some(bundle)) = self.read() else { return Ok(()) };
        if bundle.integrated {
            self.out.info(NAME, format!("配布設定を読みます: {}(日報複合ツールの大設定がまとめたファイル)", bundle.file));
        }
        let done = match self.apply(&bundle, false) {
            Err(r) if r.code == "failed" => return Ok(()), // 理由はもう記録した
            other => other?,
        };
        if !done.applied.is_empty() {
            let kept = if done.kept.is_empty() { "なし".into() } else { done.kept.join(", ") };
            self.out.log(NAME, Level::Info, format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {kept})", done.applied.join(", ")));
        }
        Ok(())
    }

    /// 設定の画面から。すでにあるものも上書きする
    pub fn reapply(&self, password: &str) -> Result<Done, Refusal> {
        self.need_password(password, "読み込み直す")?;
        let bundle = self.read().map_err(|e| failed(format!("配布設定を読めませんでした。少し待ってもう一度押してください: {e}")))?
            .ok_or_else(|| Refusal::new(400, "bad_input", "配布設定が置かれていません。"))?;
        let mut done = self.apply(&bundle, true)?;
        done.message = format!("配布設定を読み込みました({}項目: {})。", done.applied.len(), done.applied.join("・"));
        self.out.info(NAME, format!("配布設定を読み込み直しました: {}", done.applied.join(", ")));
        Ok(done)
    }
}
