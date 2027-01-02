//! 配布設定を読む・この端末へ当てる(土5。元: `tools/nippou/nippou/distribution.py`)。
//!
//! 書き出す・消す(`export` `remove`)は、設定画面(日8)と一緒に移す

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use crate::admin_password;
use crate::distribution_items::ITEMS;
use crate::log;
use crate::pyjson::{py_eq, py_repr, py_str};
use crate::pyos::file_name;
use crate::user_settings::{is_set, terminal_value, Settings, Values};

const NAME: &str = "nippou.distribution";
pub const DIR_NAME: &str = "配布設定";
const SETTINGS_NAME: &str = "設定.json";
const SOUNDS_DIRNAME: &str = "音";
const LEGACY_DIR_NAME: &str = "配布先";
const INTEGRATED_FILE: &str = "日報複合ツール.json";
const TOOL_ID: &str = "nippou";
const FORMAT: i64 = 1;
const KEY_APPLIED: &str = "distribution_applied";
const KEY_FROM_DIST: &str = "distribution_values";
const KEY_SOUND_DIR: &str = "sound_dir";
const KEY_TERMINAL_MARU: &str = "terminal_maru_sub";
const ITEM_LINE: &str = "terminal_line";
const ITEM_SOUND_NAMES: &str = "sound_names";

/// 置き場所(環境変数の読み取りは呼ぶ側)
pub struct Places {
    /// 日報の一式のフォルダー
    pub launch_dir: PathBuf,
    /// 置き場所を変えているとき(`NIPPOU_DIST_DIR`)
    pub dist_dir: Option<PathBuf>,
    /// まとめたファイルの置き場所を変えているとき(`ALLTOOLS_DISTRIBUTION_DIR`)
    pub integrated_dir: Option<PathBuf>,
    /// 配った音を写す、この端末の中のフォルダー
    pub terminal_sound_dir: PathBuf,
}

impl Places {
    pub fn folder(&self) -> PathBuf {
        self.dist_dir.clone().unwrap_or_else(|| self.launch_dir.join(DIR_NAME))
    }

    pub fn integrated_path(&self) -> Option<PathBuf> {
        if let Some(d) = &self.integrated_dir {
            return Some(d.join(INTEGRATED_FILE));
        }
        if self.dist_dir.is_some() {
            return None;
        }
        let tools = self.launch_dir.parent()?;
        let root = tools.parent()?;
        (file_name(tools) == "tools" && root.join("config").join("tools.json").is_file())
            .then(|| root.join(DIR_NAME).join(INTEGRATED_FILE))
    }
}

/// 読んだ配布設定
#[derive(Debug, Clone, Default)]
pub struct Bundle {
    pub settings: Values,
    pub sounds: Vec<PathBuf>,
    pub created_at: String,
    pub created_on: String,
    pub source: PathBuf,
    pub legacy: bool,
    pub integrated: bool,
    pub file: Option<PathBuf>,
}

/// 無い = `Ok(None)`、読めない・形が違う = 理由
type Found<T> = Result<Option<T>, String>;

fn read_json(path: &Path) -> Found<Values> {
    let fail = |why: String| format!("配布設定を読めません({}): {why}", path.display());
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(crate::pyos::open_text(&e, path))),
    };
    match crate::pyjson_read::loads(crate::pyjson_read::without_bom(&text)) {
        Ok(J::Object(o)) => Ok(Some(o)),
        Ok(_) => Err(format!("配布設定の形が違います({}): 中身が {{ }} で囲まれていません", path.display())),
        Err(why) => Err(fail(why)),
    }
}

/// その項目が持つ、設定の鍵
pub fn setting_keys(item: &str) -> &'static [&'static str] {
    ITEMS.iter().find(|i| i.0 == item).map_or(&[], |i| i.3)
}
pub fn known(key: &str) -> bool {
    ITEMS.iter().any(|i| i.3.contains(&key))
}

fn clean(raw: Option<&J>) -> Values {
    raw.and_then(J::as_object).into_iter().flatten().filter(|(k, v)| known(k) && is_set(Some(v))).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn text_of(data: &Values, key: &str) -> String {
    data.get(key).map_or_else(String::new, py_str)
}

/// `format=` に出す字
fn shown(v: Option<&J>) -> String {
    py_repr(v.unwrap_or(&J::Null))
}

fn is_format(v: Option<&J>) -> bool {
    same(v, Some(&json!(FORMAT)))
}

/// Python の `==`(どちらも無いのは同じ)
fn same(a: Option<&J>, b: Option<&J>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => py_eq(a, b),
        (a, b) => a.unwrap_or(&J::Null).is_null() && b.unwrap_or(&J::Null).is_null(),
    }
}

fn sound_files(base: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(base.join(SOUNDS_DIRNAME)).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.is_file()).collect();
    out.sort();
    out
}

/// 作った日時を比べる形(14けた)。日付まで無ければ空
pub fn stamp(text: &str) -> String {
    let digits: String = text.chars().filter(char::is_ascii_digit).take(14).collect();
    if digits.len() < 8 { String::new() } else { format!("{digits:0<14}") }
}

fn read_integrated(at: &Places) -> Found<Bundle> {
    let Some(path) = at.integrated_path() else {
        return Ok(None);
    };
    let Some(data) = read_json(&path)? else {
        return Ok(None);
    };
    let Some(J::Object(entry)) = data.get("tools").and_then(|t| t.get(TOOL_ID)) else {
        return Ok(None);
    };
    if !is_format(entry.get("format")) {
        return Err(format!("配布設定の形が違うため読みません({} の日報の分): format={}", path.display(), shown(entry.get("format"))));
    }
    let settings = clean(entry.get("settings"));
    Ok((!settings.is_empty()).then(|| Bundle {
        settings, created_at: text_of(entry, "created_at"), created_on: text_of(entry, "created_on"),
        source: at.folder(), integrated: true, file: Some(path), ..Default::default()
    }))
}

fn read_own(at: &Places) -> Found<Bundle> {
    let base = at.folder();
    if base.is_dir() {
        let file = base.join(SETTINGS_NAME);
        let data = read_json(&file)?;
        if let Some(data) = data.as_ref().filter(|d| !is_format(d.get("format"))) {
            return Err(format!("配布設定の形が違うため読みません({}): format={}", file.display(), shown(data.get("format"))));
        }
        let data = data.unwrap_or_default();
        let (settings, sounds) = (clean(data.get("settings")), sound_files(&base));
        return Ok((!settings.is_empty() || !sounds.is_empty()).then(|| Bundle {
            settings, sounds, created_at: text_of(&data, "created_at"), created_on: text_of(&data, "created_on"),
            source: base, file: Some(file), ..Default::default()
        }));
    }
    if at.dist_dir.is_some() {
        return Ok(None);
    }
    // 前の版の置き方
    for (source, file) in [(LEGACY_DIR_NAME, Some(SETTINGS_NAME)), ("config/site.json", None)] {
        let source: PathBuf = at.launch_dir.join(source.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(data) = read_json(&file.map_or_else(|| source.clone(), |f| source.join(f)))? {
            return Ok(Some(Bundle { settings: clean(Some(&J::Object(data))), source, legacy: true, ..Default::default() }));
        }
    }
    Ok(None)
}

/// 使う配布設定。日報だけのものと、まとめたものの、**新しい方**
pub fn read(at: &Places) -> Found<Bundle> {
    let (own, whole) = (read_own(at), read_integrated(at));
    let own_exists = matches!(own, Ok(Some(_)));
    match whole {
        Err(e) if !own_exists => Err(e),
        Ok(Some(mut whole)) => match own {
            Ok(Some(own)) if !own.legacy && stamp(&own.created_at) >= stamp(&whole.created_at) => Ok(Some(own)),
            _ => {
                whole.sounds = sound_files(&at.folder());
                Ok(Some(whole))
            }
        },
        _ => own,
    }
}

/// 配布設定の値(読めなければ無いものとして続ける)
pub fn value(at: &Places, key: &str) -> Option<J> {
    let bundle = read(at).unwrap_or_else(|e| {
        log::warn(NAME, &format!("{e}(無いものとして続行)"));
        None
    })?;
    match bundle.settings.get(key).filter(|v| is_set(Some(v))) {
        Some(v) => Some(v.clone()),
        None if key == KEY_SOUND_DIR && !bundle.sounds.is_empty() => Some(json!(bundle.source.join(SOUNDS_DIRNAME).display().to_string())),
        None => None,
    }
}

/// 画面に出す中身(名前, 値)。**管理者パスワードの値は出さない**
pub fn contents(bundle: &Bundle) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, label, _, keys) in ITEMS {
        let values: Vec<String> = keys.iter().filter_map(|k| bundle.settings.get(*k)).map(|v| match v {
            J::Bool(b) if ![ITEM_SOUND_NAMES, ITEM_LINE].contains(key) => if *b { "する" } else { "しない" }.into(),
            other => py_str(other),
        }).collect();
        let Some(first) = values.first() else {
            continue;
        };
        out.push((label.to_string(), match *key {
            ITEM_SOUND_NAMES => values.join("・"),
            ITEM_LINE => values.join(" "),
            admin_password::KEY => "(設定済み)".into(),
            _ => first.clone(),
        }));
    }
    if !bundle.sounds.is_empty() {
        let names: Vec<String> = bundle.sounds.iter().map(|p| file_name(p)).collect();
        out.push(("音声ファイル".into(), format!("{SOUNDS_DIRNAME}\\ に{}件({})", names.len(), names.join("・"))));
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Applied {
    pub applied: Vec<String>,
    pub kept: Vec<String>,
    /// 残した値(管理者パスワードは伏せる)
    pub kept_values: Vec<(String, String)>,
    pub error: String,
}

impl Applied {
    pub fn as_text(&self) -> String {
        if !self.error.is_empty() {
            return self.error.clone();
        }
        let mut parts = Vec::new();
        if !self.applied.is_empty() {
            parts.push(format!("読み込み {}件({})", self.applied.len(), self.applied.join("・")));
        }
        if !self.kept.is_empty() {
            let shown: Vec<String> = self.kept.iter().map(|k| match self.kept_values.iter().find(|v| v.0 == *k) {
                Some((_, v)) => format!("{k}={v}"),
                None => k.clone(),
            }).collect();
            parts.push(format!("既存を優先 {}件({} ── この端末で決めた値なので読みません。揃えるときは設定画面の「配布設定を読み込み直す」)",
                               self.kept.len(), shown.join("・")));
        }
        if parts.is_empty() { "配布設定から読み込むものはありませんでした".into() } else { format!("配布設定: {}", parts.join(" / ")) }
    }
}

type Mine<'a> = Vec<(&'a str, Option<&'a J>)>;

/// この端末で決めた値があるか(前の配布設定から来たままの値は、決めたうちに入らない)
fn decided_here(mine: &Mine, came: &Values) -> bool {
    mine.iter().any(|(k, v)| is_set(*v) && !same(came.get(*k), *v))
}

fn came_from(current: &Values) -> Values {
    current.get(KEY_FROM_DIST).and_then(J::as_object).cloned().unwrap_or_default()
}

/// いま読むと、どれが効いて、どれは端末の値が残るか
pub fn reading(at: &Places, bundle: &Bundle, stored: &Values) -> (Vec<String>, Vec<String>) {
    let came = came_from(stored);
    let (mut applied, mut kept) = (Vec::new(), Vec::new());
    for (_, label, _, keys) in ITEMS {
        let mine: Mine = keys.iter().filter(|k| bundle.settings.contains_key(**k)).map(|k| (*k, terminal_value(k, stored))).collect();
        if mine.is_empty() {
            continue;
        }
        let agrees = mine.iter().all(|(k, v)| !is_set(*v) || same(*v, bundle.settings.get(*k)));
        if agrees || !decided_here(&mine, &came) { &mut applied } else { &mut kept }.push(label.to_string());
    }
    if !bundle.sounds.is_empty() {
        let mine = stored.get(KEY_SOUND_DIR);
        let own = !is_set(mine) || mine.map(py_str) == Some(at.terminal_sound_dir.display().to_string());
        if own { &mut applied } else { &mut kept }.push("音声ファイル".into());
    }
    (applied, kept)
}

/// この端末の設定へ当てる。`overwrite` でなければ、この端末で決めた値は残す。`now` は記録に残す日時
pub fn apply(at: &Places, bundle: &Bundle, settings: &Settings, overwrite: bool, now: &str) -> Applied {
    let mut out = Applied::default();
    let current = match settings.load_checked() {
        Ok(c) => c,
        Err(e) => {
            log::warn(NAME, &format!("配布設定を読み込みませんでした(この端末の設定ファイルを読めない): {e}"));
            out.error = format!("この端末の設定ファイルを読めなかったので、配布設定を読み込みませんでした\
                                 (次の起動、または「配布設定を読み込み直す」でもう一度読みます): {e}");
            return out;
        }
    };
    let came = came_from(&current);
    let mut to_write: Values = Map::new();
    for (key, label, _, keys) in ITEMS {
        let mine: Mine = keys.iter().filter(|k| bundle.settings.contains_key(**k)).map(|k| (*k, terminal_value(k, &current))).collect();
        if mine.is_empty() {
            continue;
        }
        if !overwrite && decided_here(&mine, &came) {
            if mine.iter().any(|(k, v)| is_set(*v) && !same(*v, bundle.settings.get(*k))) {
                let value = if *key == admin_password::KEY {
                    "(伏せます)".into()
                } else {
                    mine.iter().filter(|m| is_set(m.1)).filter_map(|m| m.1.map(py_str)).collect::<Vec<_>>().join(" ")
                };
                out.kept.push(label.to_string());
                out.kept_values.push((label.to_string(), value));
            }
            continue;
        }
        if mine.iter().all(|(k, v)| same(*v, bundle.settings.get(*k))) {
            continue;
        }
        for (k, _) in &mine {
            to_write.insert(k.to_string(), bundle.settings[*k].clone());
        }
        if *key == ITEM_LINE && !mine.iter().any(|m| m.0 == KEY_TERMINAL_MARU) {
            to_write.insert(KEY_TERMINAL_MARU.into(), json!(""));
        }
        out.applied.push(label.to_string());
    }
    if !bundle.sounds.is_empty() {
        let (mine, own) = (current.get(KEY_SOUND_DIR), at.terminal_sound_dir.display().to_string());
        if overwrite || !is_set(mine) {
            if copy_sounds(at, bundle) {
                to_write.insert(KEY_SOUND_DIR.into(), json!(own));
                out.applied.push(format!("音声ファイル{}件", bundle.sounds.len()));
            }
        } else if mine.map(py_str) != Some(own) {
            out.kept.push("音声ファイル".into());
        }
    }
    let last = |k: &str| to_write.get(k).or_else(|| current.get(k));
    let mut remembered: Values = came.iter().filter(|(k, v)| same(last(k), Some(v))).map(|(k, v)| (k.clone(), v.clone())).collect();
    remembered.extend(to_write.iter().filter(|(k, _)| known(k)).map(|(k, v)| (k.clone(), v.clone())));
    if !py_eq(&J::Object(remembered.clone()), &J::Object(came)) {
        to_write.insert(KEY_FROM_DIST.into(), J::Object(remembered));
    }
    if to_write.is_empty() {
        return out;
    }
    if let Err(e) = settings.save_many(to_write) {
        out.error = format!("配布設定を、この端末の設定ファイルに書けませんでした({e})");
        out.applied.clear();
    } else if !out.applied.is_empty() {
        let _ = settings.save(KEY_APPLIED, json!({"at": now}));
    }
    out
}

/// 起動のとき。まとめた設定があれば、この端末で決めていない項目だけを読む
pub fn apply_on_start(at: &Places, settings: &Settings, now: &str) -> Applied {
    match read(at) {
        Err(error) => Applied { error, ..Applied::default() },
        Ok(None) => Applied::default(),
        Ok(Some(bundle)) => {
            let done = apply(at, &bundle, settings, false, now);
            if !done.applied.is_empty() {
                let kept = if done.kept.is_empty() { "なし".into() } else { done.kept.join(", ") };
                log::info(NAME, &format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {kept})", done.applied.join(", ")));
            }
            done
        }
    }
}

/// 何を読むかを、ログの1行にする
pub fn describe(at: &Places) -> String {
    match read(at) {
        Err(error) => error,
        Ok(None) => format!("配布設定はありません({})", at.folder().display()),
        Ok(Some(b)) => {
            let note = if b.legacy { "(前の版の置き場所)" } else if b.integrated { "(日報複合ツールの大設定がまとめたファイル)" } else { "" };
            format!("配布設定を読みます: {}{note} (設定 {}件・音 {}件)", b.file.as_ref().unwrap_or(&b.source).display(), b.settings.len(), b.sounds.len())
        }
    }
}

fn copy_sounds(at: &Places, bundle: &Bundle) -> bool {
    let dest = &at.terminal_sound_dir;
    let go = || -> io::Result<()> {
        std::fs::create_dir_all(dest)?;
        for src in &bundle.sounds {
            std::fs::write(dest.join(file_name(src)), std::fs::read(src)?)?;
        }
        Ok(())
    };
    go().inspect_err(|e| log::warn(NAME, &format!("音声ファイルを端末へ写せませんでした: {}", crate::pyos::open_text(e, dest)))).is_ok()
}

// ---------------------------------------------------------------- 設定の画面から
pub const ITEM_SOUNDS: &str = "sounds";
pub const LAUNCHERS: [&str; 2] = ["Start.vbs", "start.bat"];
const SOUNDS_LABEL: &str = "音声ファイル(「音声ファイルの参照パス」のフォルダの音を写して一緒に配る)";
const README_NAME: &str = "はじめに読む.txt";

/// 書き出すときの、この端末のこと
pub struct Terminal<'a> {
    pub settings: &'a Settings,
    /// 配る音(端末にあるもの)と、無かった音の名前、音のフォルダ
    pub sounds: (Vec<PathBuf>, Vec<String>),
    pub sound_dir: PathBuf,
    pub pc: &'a str,
    pub version: &'a str,
    /// 作った日時(`年-月-日 時:分`)
    pub now: &'a str,
}

/// 断ったわけ(種類・文)
pub type Refused = (&'static str, String);
pub const BAD_INPUT: &str = "bad_input";
pub const FAILED: &str = "failed";
pub const UNREADABLE: &str = "settings_unreadable";

/// 一式の中にあるときの、置き場所の説明。ほかは空
fn integrated_where(folder: &Path) -> String {
    let (Some(tool), name) = (folder.parent(), file_name(folder)) else { return String::new() };
    let Some((tools, root)) = tool.parent().and_then(|t| Some((t, t.parent()?))) else { return String::new() };
    if file_name(tools) != "tools" || !root.join("config").join("tools.json").is_file() {
        return String::new();
    }
    format!("日報複合ツールの一式の中の「tools\\{}\\{name}」に入っています({})。配るときは一式の scripts\\make_dist.bat を実行してください\
             (大設定と各ツールの配布設定がまとめて入ります。大設定の「配布設定」に一覧があります)。", file_name(tool), folder.display())
}

/// 設定の画面に出す、配布設定のいま。`settings` は中の値(管理者パスワードは除く)
pub fn summary(at: &Places, stored: &Values) -> J {
    let (found, folder) = (read(at), at.folder());
    let error = found.as_ref().err().cloned().unwrap_or_default();
    let bundle = found.ok().flatten();
    let b = bundle.clone().unwrap_or_default();
    let (applied, kept) = bundle.as_ref().map_or_else(Default::default, |b| reading(at, b, stored));
    let mut settings = b.settings.clone();
    let has_password = settings.shift_remove(admin_password::KEY).is_some();
    let source = match (&bundle, &b.file) { (None, _) => String::new(), (_, Some(f)) => f.display().to_string(), _ => b.source.display().to_string() };
    let mut out = json!({
        "exists": bundle.is_some(), "path": folder.display().to_string(), "where": integrated_where(&folder), "launch_dir": at.launch_dir.display().to_string(), "launchers": LAUNCHERS,
        "items": ITEMS.iter().map(|(key, label, default, _)| json!({"key": key, "label": label, "default": default})).collect::<Vec<_>>(), "files": [{"key": ITEM_SOUNDS, "label": SOUNDS_LABEL}],
        "applied_at": stored.get(KEY_APPLIED).and_then(J::as_object).and_then(|o| o.get("at")).map_or_else(String::new, py_str),
        "contents": contents(&b).iter().map(|(label, value)| json!({"label": label, "value": value})).collect::<Vec<_>>(),
        "created_at": b.created_at, "created_on": b.created_on, "legacy": b.legacy, "integrated": b.integrated, "source": source, "error": error, "reading": {"applied": applied, "kept": kept}, "settings": settings,
    });
    if bundle.is_some() {
        out["has_password"] = has_password.into();
    }
    out
}

fn readme(meta: &J, settings: &Values, sounds: &[String]) -> String {
    let mut lines = vec!["日報管理ツール 配布設定".to_string(), String::new(), format!("作成: {}({})", py_str(&meta["created_at"]), py_str(&meta["created_on"])), String::new(), "このフォルダに入っているもの".into()];
    lines.extend(contents(&Bundle { settings: settings.clone(), ..Bundle::default() }).iter().map(|(label, value)| format!("  {label}: {value}")));
    if !sounds.is_empty() {
        lines.push(format!("  音声ファイル: {SOUNDS_DIRNAME}\\ に{}件({})", sounds.len(), sounds.join("・")));
    }
    lines.join("\n") + "\n\n置き場所\n  起動用の Start.vbs / start.bat と同じフォルダに置いたままにしてください。\n\n配った先で起きること\n  起動したときにこのフォルダを読み込みます。\n  その端末にすでにある設定は、読み込みません(上書きしない)。\n  \
        音声ファイルは、音の置き場所を決めていない端末だけ、その端末の中へ写して使います。\n  揃えたいときは、設定画面の「この端末と配布」→「配布設定を読み込み直す」。\n  \
        この端末のラインは、入れていなければ配った先で1度だけ決めてください\n  (決めるまでは日報入力の画面に知らせが出ます)。\n\n\
        消してよいか\n  読み込んだあとの端末は、このフォルダが無くても同じ設定で動きます。\n  あとから配る端末のために、配るもとのフォルダには残してください。\n"
}

/// 残したものの、画面に足す文と記録に足す文。無ければ空
pub fn carried_text(carried: &[String]) -> (String, String) {
    if carried.is_empty() {
        return Default::default();
    }
    let all = carried.join("・");
    (format!("前に入れていた{all}はそのまま残しました。"), format!("(そのまま残したもの: {all})"))
}

/// 書き出した結果
pub struct Written {
    pub message: String,
    pub applied: Vec<String>,
    /// 前に入れていたので、そのまま残したもの
    pub carried: Vec<String>,
}

/// 選んだ項目の、この端末の値を、配布設定として書き出す。画面に出す文を返す
pub fn export(at: &Places, me: &Terminal, items: &[String], files: &[String]) -> Result<String, Refused> {
    write(at, me, items, files, false).map(|w| w.message)
}

/// 大設定の「まとめて書き出す」。はじめから選んである項目を書き、前に入れていたラインと音は残す
pub fn export_usual(at: &Places, me: &Terminal) -> Result<Written, Refused> {
    write(at, me, &ITEMS.iter().filter(|i| i.2).map(|i| i.0.to_string()).collect::<Vec<_>>(), &[], true)
}

/// いまの配布設定の中身(設定, 音)。中身が壊れているのは「無い」、あるのに開けないのは断り
fn previous(at: &Places) -> Result<(Values, Vec<PathBuf>), String> {
    let (base, missing) = (at.folder(), |e: &io::Error| e.kind() == io::ErrorKind::NotFound);
    let file = base.join(SETTINGS_NAME);
    if let Some(e) = std::fs::read(&file).err().filter(|e| !missing(e)) {
        return Err(crate::pyos::open_text(&e, &file));
    }
    let settings = read_json(&file).ok().flatten().filter(|d| is_format(d.get("format"))).map_or_else(Values::new, |d| clean(d.get("settings")));
    let sounds = base.join(SOUNDS_DIRNAME);
    if let Some(e) = std::fs::read_dir(&sounds).err().filter(|e| !missing(e)) {
        return Err(crate::pyos::error_text(&e, &sounds));
    }
    Ok((settings, sound_files(&base)))
}

fn write(at: &Places, me: &Terminal, items: &[String], files: &[String], keep: bool) -> Result<Written, Refused> {
    let item = |key: &str| ITEMS.iter().find(|i| i.0 == key);
    let unknown: Vec<&str> = items.iter().chain(files).map(String::as_str).filter(|k| item(k).is_none() && *k != ITEM_SOUNDS).collect();
    if !unknown.is_empty() {
        return Err((BAD_INPUT, format!("知らない項目です: {}", unknown.join(", "))));
    }
    if items.is_empty() && files.is_empty() {
        return Err((BAD_INPUT, "入れる項目を1つ以上選んでください。".into()));
    }
    let current = me.settings.load_checked().map_err(|e| {
        let what = "配布設定を書き出しませんでした";
        log::warn(NAME, &format!("{what}(この端末の設定ファイルを読めない): {e}"));
        (UNREADABLE, format!("この端末の設定ファイルを読めなかったので、{what}。少し待ってからもう一度押してください({e})。"))
    })?;
    let with_sounds = files.iter().any(|f| f == ITEM_SOUNDS);
    let (before, kept_sounds) = if keep { previous(at) } else { Ok(Default::default()) }.map_err(|e| {
        log::warn(NAME, &format!("配布設定を書き出しません(いまの配布設定を開けない): {e}"));
        (FAILED, format!("いまの配布設定を開けなかったので、書き出しませんでした(書き出すと、前に入れていたラインや音声ファイルが消えます): {e}"))
    })?;
    let any_sounds = with_sounds || !kept_sounds.is_empty();
    let mut chosen: Vec<_> = items.iter().filter_map(|k| item(k)).collect();
    if any_sounds && !chosen.iter().any(|i| i.0 == ITEM_SOUND_NAMES) {
        chosen.extend(item(ITEM_SOUND_NAMES));
    }
    let (mut settings, mut defaults) = (Values::new(), Vec::new());
    for (key, label, _, keys) in &chosen {
        if any_sounds && *key == KEY_SOUND_DIR {
            continue;
        }
        if !kept_sounds.is_empty() && *key == ITEM_SOUND_NAMES && keys.iter().any(|k| before.contains_key(*k)) {
            // 残した音と、名前をそろえる
            settings.extend(keys.iter().filter_map(|k| Some((k.to_string(), before.get(*k)?.clone()))));
            continue;
        }
        let found: Vec<_> = keys.iter().filter_map(|k| Some((k.to_string(), terminal_value(k, &current)?.clone()))).filter(|(_, v)| is_set(Some(v))).collect();
        if found.is_empty() && *key != ITEM_SOUND_NAMES {
            defaults.push(*label);
        }
        settings.extend(found);
    }
    let mut carried = Vec::new();
    if !kept_sounds.is_empty() {
        carried.push(format!("音声ファイル {} 個", kept_sounds.len()));
    }
    if let Some(line) = item(ITEM_LINE).filter(|line| !chosen.iter().any(|c| c.0 == line.0)) {
        let found: Vec<(String, J)> = line.3.iter().filter_map(|k| Some((k.to_string(), before.get(*k)?.clone()))).collect();
        if !found.is_empty() {
            chosen.push(line);
            carried.push(format!("ライン({})", found.iter().map(|(_, v)| py_str(v)).collect::<Vec<_>>().join(" ")));
            settings.extend(found);
        }
    }
    let (sounds, missing) = if with_sounds { (&me.sounds.0[..], &me.sounds.1[..]) } else { (&kept_sounds[..], &[][..]) };
    if with_sounds && sounds.is_empty() {
        return Err((BAD_INPUT, format!("この端末の音声ファイルが見つからないので、音を入れられません({})。", me.sound_dir.display())));
    }
    if settings.is_empty() && sounds.is_empty() {
        return Err(("nothing", format!("書き出せる設定がありません({} はこの端末で変えていないため既定のままです)。", defaults.join("・"))));
    }
    let target = at.folder();
    let labels: Values = ITEMS.iter().flat_map(|i| i.3.iter().map(|k| (k.to_string(), json!(i.1)))).filter(|(k, _)| settings.contains_key(k)).collect();
    let meta = json!({"format": FORMAT, "created_at": me.now, "created_on": me.pc, "version": me.version, "labels": labels, "settings": settings});
    let names: Vec<String> = sounds.iter().map(|p| file_name(p)).collect();
    let staging = crate::pyos::with_suffix(&target, ".作成中");
    let _ = std::fs::remove_dir_all(&staging);
    if let Err(why) = write_all(&staging, &target, &meta, &readme(&meta, &settings, &names), sounds) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err((FAILED, format!("{} に書けませんでした: {why}", target.display())));
    }
    let mut told: Vec<String> = chosen.iter().filter(|i| i.3.iter().any(|k| settings.contains_key(*k))).map(|i| i.1.to_string()).collect();
    if !sounds.is_empty() {
        told.push(format!("音声ファイル{}件", sounds.len()));
    }
    let place = Some(integrated_where(&target)).filter(|t| !t.is_empty()).unwrap_or_else(|| {
        format!("起動用の Start.vbs と同じフォルダの「{}」に入っています({})。配るときは scripts\\make_dist.bat で配布用フォルダを作ってください(このフォルダも入ります)。", file_name(&target), target.display())
    });
    let (left, noted) = carried_text(&carried);
    let mut message = format!("配布設定を書き出しました({}項目)。{left}{place}", told.len());
    if !defaults.is_empty() {
        message += &format!(" 既定のままなので入れていないもの(配った先も既定で動きます): {}。", defaults.join("・"));
    }
    if !missing.is_empty() {
        message += &format!(" この端末に無かった音: {}(配った先では文言だけ出ます)。", missing.join("・"));
    }
    log::info(NAME, &format!("配布設定を書き出しました: {}{noted}", told.join(", ")));
    Ok(Written { message, applied: told, carried })
}

/// 別の名前で作り切ってから、前のものと入れ替える
fn write_all(staging: &Path, target: &Path, meta: &J, readme: &str, sounds: &[PathBuf]) -> Result<(), String> {
    use crate::pyos::{error_text, make_dirs, open_text, os_text};
    let put = |name: &str, text: String| {
        let path = staging.join(name);
        std::fs::write(&path, os_text(&text)).map_err(|e| open_text(&e, &path))
    };
    make_dirs(staging)?;
    put(SETTINGS_NAME, crate::pyjson::dumps_indent(meta, 2) + "\n")?;
    if !sounds.is_empty() {
        let dir = staging.join(SOUNDS_DIRNAME);
        make_dirs(&dir)?;
        for src in sounds {
            let to = dir.join(file_name(src));
            std::fs::read(src).map_err(|e| open_text(&e, src)).and_then(|body| std::fs::write(&to, body).map_err(|e| open_text(&e, &to)))?;
        }
    }
    put(README_NAME, format!("\u{feff}{readme}"))?;
    if target.exists() {
        std::fs::remove_dir_all(target).map_err(|e| error_text(&e, target))?;
    }
    std::fs::rename(staging, target).map_err(|e| error_text(&e, staging) + &format!(" -> '{}'", target.display()))
}

pub fn remove(at: &Places) -> Result<String, Refused> {
    let target = at.folder();
    if target.exists() {
        std::fs::remove_dir_all(&target).map_err(|e| (FAILED, format!("消せませんでした: {}", crate::pyos::error_text(&e, &target))))?;
    }
    log::info(NAME, "配布設定を消しました");
    Ok("配布設定を消しました。この端末の設定はそのままです。".into())
}

/// この端末で決めた値も、配布設定にそろえる
pub fn reapply(at: &Places, settings: &Settings, now: &str) -> Result<String, Refused> {
    let bundle = read(at).map_err(|why| (BAD_INPUT, why))?.ok_or_else(|| (BAD_INPUT, "配布設定が置かれていません。".into()))?;
    let done = apply(at, &bundle, settings, true, now);
    if !done.error.is_empty() {
        return Err((FAILED, done.error));
    }
    Ok(if done.applied.is_empty() { "この端末はもう配布設定のとおりです。".into() } else { format!("配布設定を読み込みました({}項目: {})", done.applied.len(), done.applied.join("・")) })
}
