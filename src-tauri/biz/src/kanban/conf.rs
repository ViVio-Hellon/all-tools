//! この端末の設定ファイル(元: `kanban/config.py`)。
//!
//! 書くのは、組み込みの既定と違う値だけ。**読めないあいだは書かない**(書くと、ほかの設定が既定の値に戻る)

use std::io;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value as J};

use super::access::Identity;
use super::lines::display_name;
use super::text;
use crate::admin_password::{salt, ITERATIONS};
use crate::log;
use crate::pyjson::{dumps_indent, py_eq, py_str};
use crate::pynum::{py_float, strip};
use crate::pyos::{self, error_text, with_suffix};
use crate::pypath::{join, parent_text, path_text};

const NAME: &str = "kanban.config";
const FORMAT_KEY: &str = "_形式";
const MIGRATED: &str = "_アプリのフォルダから引き継いだ";
/// 空は「決めていない」と読む項目
const BLANK_IS_UNSET: [&str; 10] = ["shared_db_path", "access_db_path", "history_db_path", "csv_dir", "accdb_path", "sqlite_path", "log_dir", "manual_path", "admin_password_hash", "line"];
/// 全部の項目を書き出していた、前の版の印
const OLD_DUMP: [&str; 4] = ["import_on_startup", "frames_per_row", "busy_timeout_ms", "max_retry"];
const LABELS: [(&str, &str); 7] = [("shared_db_path", "接続先(共有DB)"), ("import_interval_sec", "取り込み間隔"), ("export_interval_sec", "書き戻し間隔"), ("auto_print", "自動印刷"),
    ("mistake_minutes", "押し間違いとみなす時間"), ("admin_password_hash", "管理者パスワード"), ("line", "担当ライン")];
const ACCESS_DB: &str = "梱包資材マスタ.sqlite3";
pub const HISTORY_DB: &str = "看板履歴.sqlite3";

pub type Values = Map<String, J>;

/// この PC の事情(置き場所・版・名前・既定の値)。環境変数や置き場所の決まりは、渡す側が見る
#[derive(Clone, Default)]
pub struct Facts {
    /// `--config` で決めた設定ファイル。無ければ空
    config: String,
    settings: String,
    /// 前の版が、アプリのフォルダに置いていた設定ファイル
    legacy: String,
    pub builtin: Values,
    /// 決めていないときの共有DB
    pub shared: String,
    admin_env: String,
    admin_hash: String,
    /// 配布設定のフォルダと、大設定がまとめたファイル
    pub dist: String,
    pub dist_whole: Option<String>,
    pub local: String,
    pub me: Identity,
    pub host: String,
    pub started_at: J,
    pub app: J,
}
impl Facts {
    pub fn new(given: &J) -> Self {
        let t = |k: &str| text(given, k);
        Self {
            config: t("config"), settings: t("settings"), legacy: t("legacy"), builtin: given["builtin"].as_object().cloned().unwrap_or_default(), shared: t("shared"), admin_env: t("admin_env"),
            admin_hash: t("admin_hash"), dist: t("dist"), dist_whole: given["dist_whole"].as_str().map(Into::into), local: t("local"), me: Identity { login: t("login"), pc: t("pc") }, host: t("host"),
            started_at: given["started_at"].clone(), app: given["app"].clone(),
        }
    }
    /// 手元の置き場の中のフォルダ
    pub fn local_dir(&self, name: &str) -> String {
        join(&self.local, name)
    }
}

/// 設定を読めない・書けない
#[derive(Debug)]
pub enum Trouble {
    /// 設定ファイルは**あるのに読めなかった**(ほかの処理が開いている・権限)
    Unreadable(String),
    Io(String),
}
impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Self::Unreadable(t) | Self::Io(t)) = self;
        f.write_str(t)
    }
}
type Done<T> = Result<T, Trouble>;

fn label(key: &str) -> &str {
    LABELS.iter().find(|(k, _)| *k == key).map_or(key, |(_, l)| l)
}

/// JSON の文字。頭の目印(BOM)は読み飛ばす
pub fn parse(text: &str) -> Result<J, String> {
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|e| e.to_string())
}

/// 無ければ空。**中身が壊れていれば `None`**。読めなければ、少し待ってやり直す
fn read_raw(path: &Path) -> Done<Option<Values>> {
    let mut tries = 3;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(parse(&text).ok().and_then(|v| if let J::Object(o) = v { Some(o) } else { None })),
            Err(e) if pyos::is_missing(&e) => return Ok(Some(Values::new())),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(None),
            Err(e) => {
                tries -= 1;
                if tries == 0 {
                    return Err(Trouble::Unreadable(format!("この端末の設定ファイルを読めませんでした(ほかの処理が開いている・権限が無い、など): {}: {}", path.display(), pyos::open_text(&e, path))));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// 知っている項目だけを、組み込みの既定と同じ型にする。型の違う値は読まない
pub fn clean(raw: &Values, builtin: &Values) -> Values {
    let mut out = Values::new();
    for (key, value) in raw {
        let word = || strip(&py_str(value)).to_lowercase();
        let kept = match builtin.get(key) {
            None => None,
            Some(J::Bool(_)) => match value {
                J::Bool(_) => Some(value.clone()),
                _ if ["true", "1", "する", "yes", "on"].contains(&word().as_str()) => Some(true.into()),
                _ if ["false", "0", "しない", "no", "off", ""].contains(&word().as_str()) => Some(false.into()),
                _ => None,
            },
            Some(J::Number(_)) if value.is_boolean() => None,
            Some(J::Number(_)) => py_float(strip(&py_str(value))).filter(|n| n.fract() == 0.0 && *n >= 0.0).map(|n| (n as i64).into()),
            Some(_) if value.is_null() || value.is_array() || value.is_object() => None,
            Some(_) => Some(py_str(value).into()),
        };
        if let Some(v) = kept {
            out.insert(key.clone(), v);
        }
    }
    out
}

fn is_blank(key: &str, value: &J) -> bool {
    BLANK_IS_UNSET.contains(&key) && strip(&py_str(value)).is_empty()
}

/// 書いてある値(決めていないものは入らない)
fn read_local(path: &Path, builtin: &Values) -> Done<Values> {
    let raw = read_raw(path)?.unwrap_or_default();
    let old = !raw.contains_key(FORMAT_KEY) && OLD_DUMP.iter().all(|k| raw.contains_key(*k));
    Ok(clean(&raw, builtin).into_iter().filter(|(k, v)| !(is_blank(k, v) || old && builtin.get(k).is_some_and(|b| py_eq(v, b)))).collect())
}

fn write_json(path: &Path, values: &Values) -> Done<()> {
    let io = |e: io::Error, at: &Path| Trouble::Io(error_text(&e, at));
    let swap = |from: &Path, to: &Path| pyos::replace(from, to, 20, Duration::from_millis(50));
    if let Some(up) = path.parent() {
        std::fs::create_dir_all(up).map_err(|e| io(e, up))?;
    }
    if read_raw(path)?.is_none() {
        // 壊れた中身は、消さずによけておく
        swap(path, &with_suffix(path, &format!(".読めなかった_{}", chrono::Local::now().format("%Y%m%d%H%M%S")))).map_err(|e| io(e, path))?;
    }
    let temp = with_suffix(path, &format!(".{}.tmp", pyos::unique()));
    std::fs::write(&temp, pyos::os_text(&dumps_indent(&J::Object(values.clone()), 2))).and_then(|()| swap(&temp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        io(e, path)
    })
}

/// `{"_形式": 2, **元の中身}`
fn with_format(raw: Values) -> Values {
    let mut out = Values::new();
    out.insert(FORMAT_KEY.into(), 2.into());
    out.extend(raw);
    out
}

/// 添え書き(`_` で始まる鍵)の1つ。ふだんの設定ファイルのもの
pub fn read_meta(facts: &Facts, key: &str) -> Done<J> {
    Ok(read_raw(Path::new(&facts.settings))?.and_then(|mut raw| raw.remove(key)).unwrap_or_default())
}
pub fn write_meta(facts: &Facts, key: &str, value: J) -> Done<()> {
    let path = Path::new(&facts.settings);
    let mut all = with_format(read_raw(path)?.unwrap_or_default());
    all.insert(key.into(), value);
    write_json(path, &all)
}

/// 前の版の設定を、1度だけ引き継ぐ。この端末で決めた値は残す
fn migrate(path: &Path, facts: &Facts) -> Done<()> {
    let old = Path::new(&facts.legacy);
    if !old.is_file() {
        return Ok(());
    }
    let Some(raw) = read_raw(path)?.filter(|r| r.get(MIGRATED).is_none_or(|v| *v != facts.legacy)) else {
        return Ok(());
    };
    let wanted = match read_raw(old) {
        Ok(found) => found.unwrap_or_default().into_iter().filter(|(k, v)| !k.starts_with('_') && k != "mode" && !is_blank(k, v) && !(BLANK_IS_UNSET.contains(&k.as_str()) && v.is_null())).collect(),
        Err(why) => {
            log::warn(NAME, &format!("アプリのフォルダの設定を読めないため、今回は引き継ぎません(次の起動でもう一度): {why}"));
            return Ok(());
        }
    };
    let have = read_local(path, &facts.builtin)?;
    let carried: Values = clean(&wanted, &facts.builtin).into_iter().filter(|(k, _)| !have.contains_key(k)).collect();
    let mut all = with_format(raw);
    all.extend(carried.clone());
    all.insert(MIGRATED.into(), facts.legacy.clone().into());
    if write_json(path, &all).is_ok() && !carried.is_empty() {
        let mut names: Vec<&String> = carried.keys().collect();
        names.sort();
        log::info(NAME, &format!("アプリのフォルダの設定を引き継ぎました: {}({})", facts.legacy, names.iter().map(|k| label(k)).collect::<Vec<_>>().join("、")));
    }
    Ok(())
}

/// いまの設定。ファイルに無い項目は、組み込みの既定
pub struct Conf<'a> {
    facts: &'a Facts,
    values: Values,
    pub path: String,
    /// 設定ファイルが**あるのに読めなかった**わけ
    pub unreadable: String,
}

impl<'a> Conf<'a> {
    /// 画面が見る設定(`--config` があれば、そのファイル1つ)
    pub fn load(facts: &'a Facts) -> Self {
        Self::of(facts, if facts.config.is_empty() { None } else { Some(&facts.config) })
    }
    /// 配布設定が見る設定(いつも、ふだんの設定ファイル)
    pub fn usual(facts: &'a Facts) -> Self {
        Self::of(facts, None)
    }
    fn of(facts: &'a Facts, path: Option<&str>) -> Self {
        let at = path_text(path.unwrap_or(&facts.settings));
        let file = Path::new(&at);
        let read = || {
            if path.is_none() {
                migrate(file, facts)?;
            }
            read_local(file, &facts.builtin)
        };
        let (mut values, mut unreadable) = (facts.builtin.clone(), String::new());
        match read() {
            Ok(found) => values.extend(found.into_iter().filter(|(k, _)| k != "mode")),
            Err(why) => {
                log::warn(NAME, &format!("この端末の設定ファイルを読めないため、組み込みの既定で動きます(読めるようになるまで、設定は保存しません): {why}"));
                unreadable = why.to_string();
            }
        }
        Self { facts, values, path: at, unreadable }
    }

    pub fn get(&self, key: &str) -> &J {
        self.values.get(key).unwrap_or(&J::Null)
    }
    pub fn text(&self, key: &str) -> String {
        self.get(key).as_str().unwrap_or("").into()
    }
    /// 設定ファイルを読めているか(無いのは読めている)
    pub fn readable(&self) -> Done<()> {
        if self.unreadable.is_empty() { Ok(()) } else { Err(Trouble::Unreadable(self.unreadable.clone())) }
    }
    pub fn number(&self, key: &str) -> u64 {
        self.get(key).as_u64().unwrap_or(0)
    }
    /// 起動の記録に残す、どの設定ファイルを読んだか。読めなければ `Err`
    pub fn described(&self) -> Result<String, String> {
        let path = Path::new(&self.path);
        match read_raw(path) {
            Err(why) => Err(format!("設定ファイル: 読めませんでした({why})")),
            Ok(None) => Err(format!("設定ファイル: 読めませんでした(JSON の形が違います: {})", self.path)),
            Ok(Some(_)) if !path.is_file() => Ok(format!("設定ファイル: なし(組み込みの既定で動きます: {})", self.path)),
            Ok(Some(_)) => {
                let found = read_local(path, &self.facts.builtin).map_err(|why| format!("設定ファイル: 読めませんでした({why})"))?;
                let mut keys: Vec<&String> = found.keys().collect();
                keys.sort();
                let names = keys.iter().map(|k| label(k)).collect::<Vec<_>>().join("、");
                Ok(format!("設定ファイル: 読み込みました({} / {})", self.path, if names.is_empty() { "(既定のまま)" } else { &names }))
            }
        }
    }
    pub fn has(&self, key: &str) -> bool {
        !strip(&self.text(key)).is_empty()
    }
    pub fn set(&mut self, key: &str, value: J) {
        self.values.insert(key.into(), value);
    }
    /// この端末で決めた値(配布設定に入れるもの)
    pub fn present(&self) -> Done<Values> {
        if !self.unreadable.is_empty() {
            return Err(Trouble::Unreadable(self.unreadable.clone()));
        }
        let mut out = read_local(Path::new(&self.path), &self.facts.builtin)?;
        if !self.text("line").is_empty() {
            out.insert("line".into(), self.get("line").clone());
        }
        Ok(out)
    }

    pub fn save(&self) -> Done<()> {
        if !self.unreadable.is_empty() {
            return Err(Trouble::Unreadable(format!("この端末の設定ファイルを読めないため、保存しませんでした(書くと、ほかの設定が既定の値に戻るため)。少し待ってやり直してください: {}", self.unreadable)));
        }
        let path = Path::new(&self.path);
        let now = read_raw(path)?;
        let mut all = with_format(now.clone().unwrap_or_default().into_iter().filter(|(k, _)| k.starts_with('_') && k != FORMAT_KEY).collect());
        for (key, usual) in &self.facts.builtin {
            let value = self.get(key);
            if key != "mode" && !py_eq(value, usual) && !is_blank(key, value) {
                all.insert(key.clone(), value.clone());
            }
        }
        if now.is_some_and(|n| py_eq(&J::Object(n), &J::Object(all.clone()))) {
            return Ok(());
        }
        write_json(path, &all)
    }

    // ---------------------------------------------------------------- 置き場所
    fn or(&self, key: &str, other: impl FnOnce() -> String) -> String {
        Some(self.text(key)).filter(|t| !t.is_empty()).unwrap_or_else(other)
    }
    pub fn shared(&self) -> String {
        self.or("shared_db_path", || self.facts.shared.clone())
    }
    /// 決めていないときの場所(共有DB と同じフォルダ)
    pub fn access_beside(&self) -> String {
        beside(&self.shared(), ACCESS_DB)
    }
    pub fn history_beside(&self) -> String {
        beside(&self.shared(), HISTORY_DB)
    }
    pub fn access(&self) -> String {
        self.or("access_db_path", || self.access_beside())
    }
    pub fn history(&self) -> String {
        self.or("history_db_path", || self.history_beside())
    }
    pub fn csv_dir(&self) -> String {
        self.or("csv_dir", || self.facts.local_dir("export"))
    }
    pub fn log_dir(&self) -> String {
        self.or("log_dir", || self.facts.local_dir("logs"))
    }
    pub fn line_label(&self) -> String {
        display_name(&self.text("line")).into()
    }

    // ---------------------------------------------------------------- 管理者パスワード
    /// 合うか。設定を読めないあいだは、確かめない
    pub fn password_matches(&self, password: &str) -> Done<bool> {
        if !self.unreadable.is_empty() {
            return Err(Trouble::Unreadable(format!("この端末の設定ファイルを読めないため、管理者パスワードを確かめられません(少し待ってやり直してください): {}", self.unreadable)));
        }
        let mine = self.text("admin_password_hash");
        Ok(if mine.is_empty() && !self.facts.admin_env.is_empty() {
            same(password.as_bytes(), self.facts.admin_env.as_bytes())
        } else {
            matches(password, if mine.is_empty() { &self.facts.admin_hash } else { &mine })
        })
    }
}

pub fn beside(path: &str, name: &str) -> String {
    path_text(&join(&parent_text(&path_text(path)), name))
}

/// 中身の違いで時間が変わらない比べ方
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |bad, (x, y)| bad | (x ^ y)) == 0
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn digest(password: &str, salt: &[u8]) -> String {
    hex(&pbkdf2::pbkdf2_hmac_array::<sha2::Sha256, 32>(password.as_bytes(), salt, ITERATIONS))
}
/// `<塩>$<結果>`(どちらも16進)
pub fn hash_password(password: &str) -> String {
    let salt = salt();
    format!("{}${}", hex(&salt), digest(password, &salt))
}
fn matches(password: &str, stored: &str) -> bool {
    let Some((salt, want)) = stored.split_once('$') else {
        return false;
    };
    let salt: Option<Vec<u8>> = (salt.is_ascii() && salt.len() % 2 == 0).then(|| (0..salt.len()).step_by(2).map(|i| u8::from_str_radix(&salt[i..i + 2], 16).ok()).collect()).flatten();
    salt.is_some_and(|salt| same(digest(password, &salt).as_bytes(), want.as_bytes()))
}

/// 場所1つと、そこにあるか
pub fn item(label: &str, path: &str, what: &str, folder: bool) -> J {
    let at = Path::new(path);
    json!({"label": label, "path": path, "what": what, "exists": if folder { at.is_dir() } else { at.is_file() }})
}
