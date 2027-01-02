//! 配布設定(元: `kanban/distribution.py`)。書き出す・消す・この端末へ読み込み直す・画面に出す

use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use serde_json::{json, Map, Value as J};

use super::conf::{self, beside, clean as typed, read_meta, write_meta, Conf, Facts, Trouble, Values, HISTORY_DB};
use super::lines::display_name;
use super::store::source_key;
use crate::distribution::stamp;
use crate::log;
use crate::pyjson::{dumps_indent, py_eq, py_str};
use crate::pynum::strip;
use crate::pyos::{self, error_text, file_name, os_text, with_suffix};

const NAME: &str = "kanban.distribution";
const SETTINGS: &str = "設定.json";
const README: &str = "はじめに読む.txt";
const OLD_SETTINGS: &str = "config.json";
const TOOL_ID: &str = "kanban";
const META_APPLIED: &str = "_配布設定を読み込んだ日時";
const META_FROM: &str = "_配布設定から読み込んだ値";

/// (鍵, 名前, はじめから選んでおくか)
const ITEMS: [(&str, &str, bool); 11] = [
    ("shared_db_path", "接続先(共有DB)", true), ("access_db_path", "アクセス権限の置き場所(梱包資材マスタ)", true), ("history_db_path", "看板履歴の置き場所(看板履歴.sqlite3)", true),
    ("import_interval_sec", "取り込み間隔", true), ("export_interval_sec", "書き戻し間隔", true), ("auto_print", "自動印刷", true), ("mistake_minutes", "押し間違いとみなす時間(看板集計)", true),
    ("admin_password_hash", "管理者パスワード", true), ("line", "担当ライン(端末ごとに違う)", false), ("csv_dir", "CSV の書き出し先(端末ごとに違ってよい)", false),
    ("log_dir", "記録(ログ)の置き場所(共有フォルダに集めるなら配る)", false),
];

fn find(key: &str) -> Option<&'static str> {
    ITEMS.iter().find(|i| i.0 == key).map(|i| i.1)
}
fn label(key: &str) -> &'static str {
    find(key).unwrap_or("")
}
fn labels<'a>(keys: impl IntoIterator<Item = &'a String>) -> Vec<&'static str> {
    keys.into_iter().map(|k| label(k)).collect()
}

/// 読んだ配布設定
struct Bundle {
    settings: Values,
    created_at: String,
    created_on: String,
    legacy: bool,
    integrated: bool,
    file: String,
}

/// した結果
#[derive(Default)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    pub applied: Vec<&'static str>,
    pub kept: Vec<&'static str>,
    pub checks: Vec<J>,
    /// 前に入れていたので、値のまま残したもの
    pub carried: Vec<String>,
}
fn no(reason: &'static str, message: String) -> Outcome {
    Outcome { message, reason, ..Outcome::default() }
}

/// あるか。`strict` なら、確かめられないことを理由にして返す
fn there(path: &Path, folder: bool, strict: bool) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(if folder { m.is_dir() } else { m.is_file() }),
        Err(e) if strict && !pyos::is_missing(&e) => Err(format!("配布設定を確かめられませんでした: {}({})", path.display(), error_text(&e, path))),
        Err(_) => Ok(false),
    }
}
fn load(path: &Path, what: &str, strict: bool) -> Result<J, String> {
    let read = std::fs::read_to_string(path).map_err(|e| crate::pyos::open_text(&e, path)).and_then(|t| conf::parse(&t));
    match read {
        Err(why) if strict => Err(format!("{what}を読めませんでした: {}({why})", path.display())),
        Err(why) => {
            log::warn(NAME, &format!("{what}を読めませんでした: {why}"));
            Ok(J::Null)
        }
        ok => ok,
    }
}
fn field(data: &J, key: &str) -> String {
    data.get(key).map_or_else(String::new, py_str)
}
fn clean(raw: &J, facts: &Facts) -> Values {
    let wanted: Values = raw.as_object().into_iter().flatten().filter(|(k, v)| find(k).is_some() && !v.is_null() && !strip(&py_str(v)).is_empty()).map(|(k, v)| (k.clone(), v.clone())).collect();
    typed(&wanted, &facts.builtin)
}
fn is_format(data: &J) -> bool {
    data.get("format").is_some_and(|f| py_eq(f, &json!(1)))
}

fn read_folder(facts: &Facts, strict: bool) -> Result<Option<Bundle>, String> {
    let folder = Path::new(&facts.dist);
    if !there(folder, true, strict)? {
        return Ok(None);
    }
    let path = folder.join(SETTINGS);
    if there(&path, false, strict)? {
        let data = load(&path, "配布設定", strict)?;
        if data.is_null() {
            return Ok(None);
        }
        if !is_format(&data) {
            log::warn(NAME, &format!("配布設定の形が違うため読みません: {}", path.display()));
            return Ok(None);
        }
        return Ok(Some(Bundle { settings: clean(&data["settings"], facts), created_at: field(&data, "created_at"), created_on: field(&data, "created_on"), legacy: false, integrated: false,
                                file: path.display().to_string() }));
    }
    let old = folder.join(OLD_SETTINGS);
    if there(&old, false, strict)? {
        let data = load(&old, "前の版の配布設定", strict)?;
        return Ok(data.is_object().then(|| Bundle { settings: clean(&data, facts), created_at: field(&data, "_保存日時"), created_on: field(&data, "_保存した端末"), legacy: true, integrated: false, file: String::new() }));
    }
    Ok(None)
}

/// 大設定がまとめたファイルの、看板の分
fn read_whole(facts: &Facts, strict: bool) -> Result<Option<Bundle>, String> {
    let Some(text) = &facts.dist_whole else {
        return Ok(None);
    };
    let path = Path::new(text);
    if !there(path, false, strict)? {
        return Ok(None);
    }
    let data = load(path, "日報複合ツールの配布設定", strict)?;
    let Some(entry) = data.get("tools").and_then(|t| t.get(TOOL_ID)).filter(|e| e.is_object()) else {
        return Ok(None);
    };
    if !is_format(entry) {
        log::warn(NAME, &format!("日報複合ツールの配布設定の看板の分は形が違うため読みません: {text}"));
        return Ok(None);
    }
    let settings = clean(&entry["settings"], facts);
    Ok((!settings.is_empty()).then(|| Bundle { settings, created_at: field(entry, "created_at"), created_on: field(entry, "created_on"), legacy: false, integrated: true, file: text.clone() }))
}

/// 使う配布設定。看板だけのものと、まとめたものの、新しい方
fn read(facts: &Facts, strict: bool) -> Result<Option<Bundle>, String> {
    let (own, whole) = (read_folder(facts, strict)?, read_whole(facts, strict)?);
    Ok(match (own, whole) {
        (own, None) => own,
        (Some(own), Some(whole)) if !own.legacy && stamp(&own.created_at) >= stamp(&whole.created_at) => Some(own),
        (_, whole) => whole,
    })
}

/// 画面に出す値。**管理者パスワードは出さない**
fn show(key: &str, value: &J) -> String {
    match value {
        _ if key == "admin_password_hash" => "(設定済み)".into(),
        _ if key == "line" => display_name(&py_str(value)).into(),
        J::Bool(b) => if *b { "する" } else { "しない" }.into(),
        _ if key.ends_with("_sec") => format!("{} 秒", py_str(value)),
        _ if key == "mistake_minutes" => format!("{} 分", py_str(value)),
        _ => Some(py_str(value)).filter(|t| !t.is_empty()).unwrap_or_else(|| "(既定)".into()),
    }
}

/// 配るフォルダに入れた配布設定の中身(メモと画面に出す)
pub(super) fn packed(facts: &Facts, folder: &Path) -> Vec<String> {
    let mut there = facts.clone();
    (there.dist, there.dist_whole) = (folder.display().to_string(), None);
    let Ok(Some(bundle)) = read_folder(&there, false) else {
        return vec!["  (読めませんでした)".into()];
    };
    let mut lines: Vec<String> = bundle.settings.iter().map(|(k, v)| format!("  {}: {}", label(k), show(k, v))).collect();
    if !bundle.created_at.is_empty() {
        lines.push(format!("  (作成 {} / {})", bundle.created_at, bundle.created_on));
    }
    if lines.is_empty() { vec!["  (中身がありません)".into()] } else { lines }
}

/// 起動の記録に残す、何を読むかの1行
pub(super) fn describe(facts: &Facts) -> String {
    let (folder, found) = (Path::new(&facts.dist), read(facts, false).ok().flatten());
    let what = |b: &Bundle| format!("設定 {}件: {}", b.settings.len(), labels(b.settings.keys()).join("、"));
    match found {
        Some(b) if b.integrated => format!("配布設定を読みます: {}(日報複合ツールの大設定がまとめたファイル。{})", b.file, what(&b)),
        _ if !folder.is_dir() => format!("配布設定はありません({})", folder.display()),
        None => format!("配布設定を読めません({}): 無い・JSON の形が違う・format が違う・知っている項目が1つも無い、のどれか(無いものとして続けます)", folder.join(SETTINGS).display()),
        Some(b) => format!("配布設定を読みます: {}({})", folder.display(), what(&b)),
    }
}

/// 一式の中に入っているときの、配り方の案内。単体なら空
fn inside(folder: &Path) -> String {
    let found = folder.parent().and_then(|tool| Some((tool, tool.parent()?, tool.parent()?.parent()?)));
    let Some((tool, _, _)) = found.filter(|(_, tools, root)| file_name(tools) == "tools" && root.join("config").join("tools.json").is_file()) else {
        return String::new();
    };
    format!("日報複合ツールの一式の中の「tools\\{}\\{}」に入っています({})。配るときは一式の scripts\\make_dist.bat を実行してください(大設定と各ツールの配布設定がまとめて入ります。大設定の「配布設定」に一覧があります)。",
            file_name(tool), file_name(folder), folder.display())
}

pub fn summary(facts: &Facts) -> J {
    let bundle = read(facts, false).unwrap_or_default();
    let (here, unreadable) = match Conf::usual(facts).present() {
        Ok(v) => (v, String::new()),
        Err(why) => (Values::new(), why.to_string()),
    };
    let usual = |key: &str| match key {
        "admin_password_hash" => "既定の値".into(),
        "line" => "未設定".into(),
        "shared_db_path" => show(key, &facts.shared.clone().into()),
        "access_db_path" | "history_db_path" => "共有DBと同じフォルダ".into(),
        "csv_dir" => "この端末のローカル領域の export".into(),
        "log_dir" => "この端末のローカル領域の logs".into(),
        _ => show(key, facts.builtin.get(key).unwrap_or(&J::Null)),
    };
    let items: Vec<J> = ITEMS.iter().map(|(key, label, on)| json!({
        "key": key, "label": label, "default": on,
        "here": match here.get(*key) { Some(v) => show(key, v), None if !unreadable.is_empty() => "(この端末の設定ファイルを読めません)".into(), None => String::new() },
        "builtin": if here.contains_key(*key) { String::new() } else { usual(key) }})).collect();
    let applied_at = read_meta(facts, META_APPLIED).map_or_else(|_| String::new(), |v| if v.is_null() { String::new() } else { py_str(&v) });
    let b = bundle.as_ref();
    let contents: Vec<J> = b.into_iter().flat_map(|b| &b.settings).map(|(k, v)| json!({"label": label(k), "value": show(k, v)})).collect();
    json!({
        "exists": b.is_some(), "path": facts.dist, "where": inside(Path::new(&facts.dist)), "legacy": b.is_some_and(|b| b.legacy), "integrated": b.is_some_and(|b| b.integrated),
        "source": b.map_or("", |b| &b.file), "unreadable": unreadable, "items": items, "applied_at": applied_at, "contents": contents,
        "created_at": b.map_or("", |b| &b.created_at), "created_on": b.map_or("", |b| &b.created_on),
    })
}

fn readme(created: &str, on: &str, settings: &Values) -> String {
    let inside: String = settings.iter().map(|(k, v)| format!("  {}: {}\n", label(k), show(k, v))).collect();
    format!("資材発注看板システム 配布設定\n\n作成: {created}({on})\n\nこのフォルダに入っているもの\n{inside}\n配った先で起きること\n  起動したときにこのフォルダを読み込みます。\n  その端末にすでにある設定は、読み込みません(上書きしない)。\n\
             \x20 揃えたいときは、設定画面の「配布設定」→「配布設定を読み込み直す」。\n\n担当ライン・モードは端末ごとに違うので、配った先で選んでください\n(担当ラインは、書き出すときに選んだ場合だけ入っています)。\n\n\
             このフォルダには管理者パスワードのハッシュと社内の共有フォルダのパスが\n入っています。関係のない場所へは置かないでください。\n")
}

/// まとめて書き出すとき、前に入れていれば値のまま残す項目と、結果に出す名前
const KEEP: [(&str, &str); 3] = [("line", "担当ライン"), ("csv_dir", "CSV の書き出し先"), ("log_dir", "記録(ログ)の置き場所")];

/// 大設定の「まとめて書き出す」。はじめから選んである項目を書き、前に入れていたものは残す
pub fn export_usual(facts: &Facts, now: NaiveDateTime) -> Outcome {
    write(facts, &ITEMS.iter().filter(|i| i.2).map(|i| i.0.to_string()).collect::<Vec<_>>(), true, now)
}

/// この端末の設定のうち、選んだものを書き出す
pub fn export(facts: &Facts, items: &[String], now: NaiveDateTime) -> Outcome {
    write(facts, items, false, now)
}

fn write(facts: &Facts, items: &[String], keep: bool, now: NaiveDateTime) -> Outcome {
    let unknown: Vec<&str> = items.iter().filter(|k| find(k).is_none()).map(String::as_str).collect();
    if !unknown.is_empty() {
        return no("bad_input", format!("知らない項目です: {}", unknown.join(", ")));
    }
    if items.is_empty() {
        return no("bad_input", "入れる項目を 1 つ以上選んでください。".into());
    }
    let here = match Conf::usual(facts).present() {
        Ok(here) => here,
        Err(why) => {
            log::warn(NAME, &format!("配布設定を書き出しません(この端末の設定を読めない): {why}"));
            return no("failed", format!("この端末の設定ファイルを読めないため、書き出しませんでした(少し待ってやり直してください): {why}"));
        }
    };
    let mut settings: Values = items.iter().filter_map(|k| Some((k.clone(), here.get(k)?.clone()))).collect();
    let mut carried = Vec::new();
    if keep {
        let before = match read_folder(facts, true) {
            Ok(b) => b.map_or_else(Values::new, |b| b.settings),
            Err(why) => {
                log::warn(NAME, &format!("配布設定を書き出しません(いまの配布設定を読めない): {why}"));
                return no("failed", format!("いまの配布設定を読めないため、書き出しませんでした(書き出すと、前に入れていた担当ラインなどが消えます): {why}"));
            }
        };
        for (key, name) in KEEP {
            if let Some(v) = before.get(key).filter(|_| !items.iter().any(|i| i == key)) {
                settings.insert(key.into(), v.clone());
                carried.push(format!("{name}({})", py_str(v)));
            }
        }
    }
    let usual = labels(items.iter().filter(|k| !here.contains_key(*k))).join("・");
    if settings.is_empty() {
        return no("nothing", format!("書き出せる設定がありません({usual} はこの端末で変えていないため既定のままです)。"));
    }
    let (folder, created) = (Path::new(&facts.dist), now.format("%Y/%m/%d %H:%M:%S").to_string());
    let names: Map<String, J> = settings.keys().map(|k| (k.clone(), label(k).into())).collect();
    let data = json!({"format": 1, "created_at": created, "created_on": facts.host, "version": facts.app["version"], "labels": names, "settings": settings});
    let staging = with_suffix(folder, ".作成中");
    // 隣に作ってから入れ替える(途中で止まっても、半端な配布設定を残さない)
    let make = || -> Result<(), String> {
        let _ = std::fs::remove_dir_all(&staging);
        let at = |path: &Path| { let path = path.to_path_buf(); move |e: std::io::Error| error_text(&e, &path) };
        std::fs::create_dir_all(&staging).map_err(at(&staging))?;
        let (file, text): (PathBuf, PathBuf) = (staging.join(SETTINGS), staging.join(README));
        std::fs::write(&file, os_text(&dumps_indent(&data, 2))).map_err(at(&file))?;
        std::fs::write(&text, format!("\u{feff}{}", readme(&created, &facts.host, &settings).replace('\n', "\r\n"))).map_err(at(&text))?;
        if folder.exists() {
            std::fs::remove_dir_all(folder).map_err(at(folder))?;
        }
        std::fs::rename(&staging, folder).map_err(at(folder))
    };
    if let Err(why) = make() {
        let _ = std::fs::remove_dir_all(&staging);
        return no("failed", format!("{} に書けませんでした: {why}", facts.dist));
    }
    let (checks, names) = (verify(facts, &settings), labels(settings.keys()));
    let bad: Vec<&str> = checks.iter().filter(|c| c["ok"] != true).filter_map(|c| c["label"].as_str()).collect();
    if !bad.is_empty() {
        let message = format!("配布設定を書き出しましたが、確認で問題が見つかりました: {}", bad.join("、"));
        return Outcome { message, reason: "verify_failed", applied: names, checks, ..Outcome::default() };
    }
    let (told, noted) = crate::distribution::carried_text(&carried);
    let whole = Some(inside(folder)).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("アプリのフォルダの直下の「{}」フォルダに入っています({})。", file_name(folder), facts.dist));
    let mut message = format!("配布設定を書き出しました({} 項目)。{told}{whole}", names.len());
    if !usual.is_empty() {
        message += &format!(" 既定のままなので入れていないもの(配った先も既定で動きます): {usual}。");
    }
    log::info(NAME, &format!("配布設定を書き出しました: {}{noted}", names.join(", ")));
    Outcome { ok: true, message, applied: names, checks, carried, ..Outcome::default() }
}

/// 書いた直後に、配った先と同じ読み方で読み戻す
fn verify(facts: &Facts, expected: &Values) -> Vec<J> {
    let folder = Path::new(&facts.dist);
    let mut out = Vec::new();
    let mut add = |label: String, ok: bool, detail: String| {
        out.push(json!({"label": label, "ok": ok, "detail": detail}));
        ok
    };
    let file = folder.join(SETTINGS);
    if !add("「配布設定」フォルダがある".into(), folder.is_dir(), facts.dist.clone()) || !add(format!("{SETTINGS} がある"), file.is_file(), file.display().to_string()) {
        return out;
    }
    let bundle = read_folder(facts, false).unwrap_or_default();
    let detail = bundle.as_ref().map_or_else(|| "読めませんでした".into(), |b| format!("{} 項目", b.settings.len()));
    add(format!("{SETTINGS} を読める(配った先と同じ読み方で)"), bundle.is_some(), detail);
    let Some(bundle) = bundle else {
        return out;
    };
    let wrong = labels(expected.iter().filter(|(k, v)| !bundle.settings.get(*k).is_some_and(|w| py_eq(v, w))).map(|(k, _)| k));
    add("書き出した値がそのまま入っている".into(), wrong.is_empty(), if wrong.is_empty() { labels(expected.keys()).join("・") } else { format!("違う: {}", wrong.join("・")) });
    let has = bundle.settings.contains_key("admin_password_hash");
    add("管理者パスワードが入っている".into(), has, if has { "" } else { "入れずに配ると、配った先は既定のパスワード(日報・カレンダー・点検表と同じ値)のままです" }.into());
    add(format!("{README} がある"), folder.join(README).is_file(), String::new());
    out
}

pub fn remove(facts: &Facts) -> Outcome {
    let folder = Path::new(&facts.dist);
    if folder.exists() {
        if let Err(e) = std::fs::remove_dir_all(folder) {
            return no("failed", format!("消せませんでした: {}", error_text(&e, folder)));
        }
    }
    log::info(NAME, "配布設定を消しました");
    Outcome { ok: true, message: "配布設定を消しました。この端末の設定はそのままです。".into(), ..Outcome::default() }
}

/// この端末で決めた値か(前の配布設定から来たまま・組み込みの場所のままなら、決めたうちに入らない)
fn decided_here(facts: &Facts, key: &str, value: &J, came: &Values) -> bool {
    if came.get(key).is_some_and(|c| py_eq(c, value)) {
        return false;
    }
    let usual = match key {
        "shared_db_path" => facts.shared.clone(),
        "access_db_path" => beside(&facts.shared, "梱包資材マスタ.sqlite3"),
        "history_db_path" => beside(&facts.shared, HISTORY_DB),
        "csv_dir" => facts.local_dir("export"),
        "log_dir" => facts.local_dir("logs"),
        _ => return true,
    };
    source_key(&py_str(value)) != source_key(&usual)
}

fn apply(facts: &Facts, bundle: &Bundle, overwrite: bool, now: NaiveDateTime) -> Result<Outcome, Trouble> {
    let mut out = Outcome { ok: true, ..Outcome::default() };
    let here = Conf::usual(facts).present()?;
    let came = if let J::Object(o) = read_meta(facts, META_FROM)? { o } else { Values::new() };
    let mut conf = Conf::usual(facts);
    let mut written = Values::new();
    for (key, value) in &bundle.settings {
        if let Some(mine) = here.get(key).filter(|_| !overwrite) {
            if py_eq(mine, value) {
                continue;
            }
            if decided_here(facts, key, mine, &came) {
                out.kept.push(label(key));
                continue;
            }
        }
        conf.set(key, value.clone());
        written.insert(key.clone(), value.clone());
        out.applied.push(label(key));
    }
    if !written.is_empty() {
        conf.save()?;
        write_meta(facts, META_APPLIED, now.format("%Y/%m/%d %H:%M:%S").to_string().into())?;
    }
    let now = Conf::usual(facts).present()?;
    let mut remembered: Values = came.iter().filter(|(k, v)| now.get(*k).is_some_and(|n| py_eq(n, v))).map(|(k, v)| (k.clone(), v.clone())).collect();
    remembered.extend(written);
    if !py_eq(&J::Object(remembered.clone()), &J::Object(came)) {
        write_meta(facts, META_FROM, J::Object(remembered))?;
    }
    Ok(out)
}

/// 起動したとき。この端末で決めた値は残す
pub fn apply_on_start(facts: &Facts, now: NaiveDateTime) -> Outcome {
    let bundle = match read(facts, true) {
        Ok(Some(b)) => b,
        Ok(None) => return Outcome { ok: true, ..Outcome::default() },
        Err(why) => {
            log::warn(NAME, &format!("配布設定を読めないため、今回は読み込みません(次に起動したときにもう一度): {why}"));
            return no("failed", format!("配布設定を読めませんでした。次に起動したときにもう一度読みます: {why}"));
        }
    };
    match apply(facts, &bundle, false, now) {
        Ok(mut done) => {
            if !done.applied.is_empty() {
                let kept = if done.kept.is_empty() { "なし".into() } else { done.kept.join(", ") };
                log::info(NAME, &format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {kept})", done.applied.join(", ")));
                done.message = "配布設定を読み込みました".into();
            }
            done
        }
        Err(Trouble::Unreadable(why)) => {
            log::warn(NAME, &format!("この端末の設定ファイルを読めないため、配布設定を読み込みませんでした(次に起動したときにもう一度): {why}"));
            no("failed", format!("この端末の設定ファイルを読めないため、配布設定を読み込みませんでした: {why}"))
        }
        Err(Trouble::Io(why)) => {
            log::warn(NAME, &format!("配布設定を読み込めませんでした(設定ファイルに書けません): {why}"));
            no("failed", format!("配布設定を読み込めませんでした: {why}"))
        }
    }
}

/// 「配布設定を読み込み直す」。この端末で決めた値も、配布設定に揃える
pub fn reapply(facts: &Facts, now: NaiveDateTime) -> Outcome {
    let bundle = match read(facts, true) {
        Ok(Some(b)) => b,
        Ok(None) => return no("bad_input", "配布設定が置かれていません。".into()),
        Err(why) => {
            log::warn(NAME, &format!("配布設定を読めないため、読み込み直しませんでした: {why}"));
            return no("failed", format!("配布設定を読めませんでした(少し待ってやり直してください): {why}"));
        }
    };
    match apply(facts, &bundle, true, now) {
        Ok(done) => Outcome { message: format!("配布設定を読み込みました({} 項目)。", done.applied.len()), ..done },
        Err(Trouble::Unreadable(why)) => {
            log::warn(NAME, &format!("この端末の設定ファイルを読めないため、配布設定を読み込み直しませんでした: {why}"));
            no("failed", format!("この端末の設定ファイルを読めないため、読み込み直しませんでした(少し待ってやり直してください): {why}"))
        }
        Err(Trouble::Io(why)) => no("failed", format!("この端末の設定に書けませんでした: {why}")),
    }
}
