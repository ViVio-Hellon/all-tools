//! 配布設定(元: `calendar_app/distribution.py`)。書き出す・消す・この端末へ当てる

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use super::admin;
use super::local::{Broken, Local, AUTO_SYNC, DATA_DIR, INTERVAL, LINE, LOG_DIR, MASTER_DIR};
use super::sources::Values;
use super::store::now_string;
use crate::admin_password::matches;
use crate::calendar_source_db::confirmed_absent;
use crate::distribution::stamp;
use crate::log;
use crate::pyjson::{dumps_indent, py_eq, py_str};
use crate::pyos::{error_text, file_name, os_text};

const NAME: &str = "distribution";
const SETTINGS: &str = "設定.json";
const README: &str = "はじめに読む.txt";
pub const APPLIED: &str = "distribution_applied";
const FROM_DIST: &str = "distribution_values";
/// (設定の鍵, 名前, はじめから選ぶか)
const ITEMS: [(&str, &str, bool); 7] = [(DATA_DIR, "保存用DBの置き場所", true), (MASTER_DIR, "マスタDBの置き場所", true), (AUTO_SYNC, "自動同期", true),
    (INTERVAL, "取り込み間隔(秒)", true), (LOG_DIR, "ログフォルダ", true), (admin::KEY, "管理者パスワード", true), (LINE, "ライン(端末ごとに違う)", false)];
const PATHS: [&str; 3] = [DATA_DIR, MASTER_DIR, LOG_DIR];
const NO_SETTINGS: &str = "この端末の設定ファイルを読めませんでした。少しして、もう一度やってください。";
const NO_BUNDLE: &str = "配布設定のファイルを読めませんでした。少しして、もう一度やってください。";

pub type Done = Result<String, admin::No>;

fn label(key: &str) -> Option<&'static str> {
    ITEMS.iter().find(|i| i.0 == key).map(|i| i.1)
}
fn labels<'a>(keys: impl IntoIterator<Item = &'a String>) -> Vec<&'static str> {
    keys.into_iter().filter_map(|k| label(k)).collect()
}
fn present(v: Option<&J>) -> bool {
    v.is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
}
fn show(key: &str, v: &J) -> String {
    match v {
        _ if key == admin::KEY => "(設定済み)".into(),
        J::Bool(b) => if *b { "する" } else { "しない" }.into(),
        v => Some(py_str(v)).filter(|t| !t.is_empty()).unwrap_or_else(|| "(既定)".into()),
    }
}

struct Bundle {
    settings: Values,
    created_at: String,
    created_on: String,
    version: String,
    integrated: bool,
    file: PathBuf,
}

fn read_json(path: &Path, what: &str) -> Result<Option<J>, String> {
    let fail = |head: &str, why: String| {
        log::warn(NAME, &format!("{what}{head}: {why}"));
        Err(format!("{NO_BUNDLE}({}: {why})", path.display()))
    };
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_absent(path) => Ok(None),
        Err(e) => fail("を読めませんでした", crate::pyos::open_text(&e, path)),
        Ok(text) => crate::pyjson_read::loads(crate::pyjson_read::without_bom(&text)).map(Some).or_else(|why| fail("の中身が読めない形でした", why)),
    }
}

fn bundle(data: &J, file: &Path, integrated: bool) -> Option<Bundle> {
    if !data.get("format").is_some_and(|f| py_eq(f, &json!(1))) {
        log::warn(NAME, &format!("配布設定の形が違うため読みません: {}", file.display()));
        return None;
    }
    let settings: Values = data.get("settings")?.as_object()?.iter().filter(|(k, v)| label(k).is_some() && present(Some(v)))
        .map(|(k, v)| (k.clone(), v.clone())).collect();
    let text = |k: &str| data.get(k).map_or_else(String::new, py_str);
    (!settings.is_empty()).then(|| Bundle { settings, created_at: text("created_at"), created_on: text("created_on"), version: text("version"), integrated, file: file.into() })
}

/// 使う配布設定。カレンダーだけのものと、まとめたものの、新しい方(同じならカレンダーだけのもの)
fn read(local: &Local) -> Result<Option<Bundle>, String> {
    let facts = &local.boot.facts;
    let path = facts.dist.join(SETTINGS);
    let own = read_json(&path, "配布設定")?.and_then(|d| bundle(&d, &path, false));
    let whole = match &facts.dist_whole {
        None => None,
        Some(p) => read_json(p, "日報複合ツールの配布設定")?.and_then(|d| bundle(d.get("tools")?.get("calendar").filter(|v| !v.is_null())?, p, true)),
    };
    Ok(match (own, whole) {
        (own, None) => own,
        (Some(own), Some(whole)) if stamp(&own.created_at) >= stamp(&whole.created_at) => Some(own),
        (_, whole) => whole,
    })
}

/// 起動の記録に残す、配布設定のいま
fn describe(local: &Local) -> String {
    let dir = &local.boot.facts.dist;
    let inside = |b: &Bundle| format!("設定 {}件: {}", b.settings.len(), labels(b.settings.keys()).join("、"));
    match read(local) {
        Err(why) => format!("{why}(今回は読み込みません。次の起動でやり直します)"),
        Ok(Some(b)) if b.integrated => format!("配布設定を読みます: {}(日報複合ツールの大設定がまとめたファイル。{})", b.file.display(), inside(&b)),
        Ok(_) if !dir.is_dir() => format!("配布設定はありません({})", dir.display()),
        Ok(None) => format!("配布設定を読めません({}): 無い・JSON の形が違う・format が違う・知っている項目が1つも無い、のどれか(無いものとして続けます)", dir.join(SETTINGS).display()),
        Ok(Some(b)) => format!("配布設定を読みます: {}({})", dir.display(), inside(&b)),
    }
}

pub fn summary(local: &Local) -> J {
    let (found, unreadable) = match read(local) {
        Ok(b) => (b, String::new()),
        Err(e) => (None, e),
    };
    let applied = local.conf().get(APPLIED).and_then(|a| a.get("at")).cloned().unwrap_or_else(|| "".into());
    let mut out = json!({
        "exists": found.is_some(), "path": local.boot.facts.dist.display().to_string(),
        "items": ITEMS.iter().map(|(k, l, d)| json!({"key": k, "label": l, "default": d})).collect::<J>(),
        "applied_at": applied, "contents": [], "created_at": "", "created_on": "", "version": "", "integrated": false, "source": "", "unreadable": unreadable,
    });
    if let Some(b) = found {
        out["contents"] = b.settings.iter().map(|(k, v)| json!({"label": label(k), "value": show(k, v)})).collect();
        out["created_at"] = b.created_at.into();
        out["created_on"] = b.created_on.into();
        out["version"] = b.version.into();
        out["integrated"] = b.integrated.into();
        out["source"] = b.file.display().to_string().into();
    }
    out
}

fn need(local: &Local, password: &str, what: &str) -> Result<(), admin::No> {
    match admin::guard(local, &["distribution"], password) {
        None => Ok(()),
        Some((admin::NEED, _)) => Err((admin::NEED, format!("配布設定を{what}には管理者パスワードが要ります。"))),
        Some(no) => Err(no),
    }
}
fn failed<T>(why: String) -> Result<T, admin::No> {
    Err(("failed", why))
}

/// 書き出した結果
pub struct Written {
    pub message: String,
    pub applied: Vec<&'static str>,
    /// 前に入れていたので、値のまま残したもの
    pub carried: Vec<String>,
}

/// この端末のいまの設定を書き出す
pub fn export(local: &Local, password: &str, items: &[String]) -> Done {
    need(local, password, "書き出す")?;
    write(local, items, false).map(|w| w.message)
}

/// 大設定の「まとめて書き出す」(パスワードは大設定が確かめた)。はじめから選んである項目を書き、前に入れていたラインは残す
pub fn export_usual(local: &Local) -> Result<Written, admin::No> {
    write(local, &ITEMS.iter().filter(|i| i.2).map(|i| i.0.to_string()).collect::<Vec<_>>(), true)
}

fn write(local: &Local, items: &[String], keep: bool) -> Result<Written, admin::No> {
    let facts = &local.boot.facts;
    let unknown: Vec<&str> = items.iter().filter(|k| label(k).is_none()).map(String::as_str).collect();
    if !unknown.is_empty() {
        return Err(("bad_input", format!("知らない項目です: {}", unknown.join(", "))));
    }
    if items.is_empty() {
        return Err(("bad_input", "入れる項目を1つ以上選んでください。".into()));
    }
    let current = match local.conf_checked() {
        Ok(c) => c,
        Err(e) => {
            log::warn(NAME, &format!("配布設定を書き出せません: {e}"));
            return failed(NO_SETTINGS.into());
        }
    };
    let mut settings: Values = items.iter().filter(|k| present(current.get(*k))).map(|k| (k.clone(), current[k].clone())).collect();
    let defaults = labels(items.iter().filter(|k| !present(current.get(*k)))).join("・");
    let mut carried = Vec::new();
    if keep && !items.iter().any(|i| i == LINE) {
        let path = facts.dist.join(SETTINGS);
        let before = read_json(&path, "配布設定").or_else(failed)?.and_then(|d| bundle(&d, &path, false));
        if let Some(line) = before.as_ref().and_then(|b| b.settings.get(LINE)) {
            settings.insert(LINE.into(), line.clone());
            carried.push(format!("ライン({})", show(LINE, line)));
        }
    }
    if settings.is_empty() {
        return Err(("nothing", format!("書き出せる設定がありません({defaults} はこの端末で変えていないため既定のままです)。")));
    }
    let created = now_string();
    let names: Map<String, J> = settings.keys().map(|k| (k.clone(), label(k).into())).collect();
    let meta = json!({"format": 1, "created_at": created, "created_on": local.boot.pc, "version": facts.version, "labels": names, "settings": settings});
    let (dir, folder) = (&facts.dist, file_name(&facts.dist));
    // 作ってから入れ替える(半分だけ新しい配布設定を残さない)
    let staging = dir.with_file_name(format!("{folder}.作成中"));
    let build = || -> Result<(), String> {
        let say = |p: &Path| { let p = p.to_path_buf(); move |e: io::Error| error_text(&e, &p) };
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(say(&staging))?;
        for (name, text) in [(SETTINGS, dumps_indent(&meta, 2)), (README, format!("\u{feff}{}", readme(local, &created, &settings)))] {
            let file = staging.join(name);
            std::fs::write(&file, os_text(&text)).map_err(say(&file))?;
        }
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(say(dir))?;
        }
        std::fs::rename(&staging, dir).map_err(say(&staging))
    };
    if let Err(why) = build() {
        let _ = std::fs::remove_dir_all(&staging);
        return failed(format!("{} に書けませんでした: {why}", dir.display()));
    }
    local.save(Values::from_iter([(APPLIED.to_string(), json!({"at": now_string()}))])).map_err(|e| ("", e.into()))?;
    let names = labels(settings.keys());
    let (told, noted) = crate::distribution::carried_text(&carried);
    let place = Some(facts.dist_where.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!(
        "ツールの直下の「{folder}」フォルダに入っています({})。配るときは tools\\make_dist.bat で配布用フォルダを作ってください(このフォルダも入ります)。", dir.display()));
    let mut message = format!("配布設定を書き出しました({}項目)。{told}{place}", names.len());
    if !defaults.is_empty() {
        message += &format!(" 既定のままなので入れていないもの(配った先も既定で動きます): {defaults}。");
    }
    let on_drive = |k: &&str| settings.get(*k).map(py_str).is_some_and(|t| {
        let mut c = t.chars();
        c.next().is_some_and(char::is_alphabetic) && c.next() == Some(':')
    });
    let drives: Vec<&str> = PATHS.iter().filter(|k| on_drive(k)).filter_map(|k| label(k)).collect();
    if !drives.is_empty() {
        message += &format!(" 注意: {} がドライブ文字(Z:\\ など)で書かれています。ドライブ文字は PC ごとに割り当てが違うことがあるので、\
                             配った先で見つからないときは \\\\サーバ名\\共有 の形で決め直してから書き出してください。", drives.join("・"));
    }
    log::info(NAME, &format!("配布設定を書き出しました: {}{noted}", names.join(", ")));
    Ok(Written { message, applied: names, carried })
}

fn readme(local: &Local, created: &str, settings: &Values) -> String {
    let facts = &local.boot.facts;
    let mut lines = vec![format!("{} 配布設定", facts.display_name), String::new(), format!("作成: {created}({} / VER{})", local.boot.pc, facts.version),
                         String::new(), "このフォルダに入っているもの".into()];
    lines.extend(settings.iter().map(|(k, v)| format!("  {}: {}", label(k).unwrap_or(k), show(k, v))));
    lines.extend(["", "配った先で起きること", "  起動したときにこのフォルダを読み込みます。", "  その端末にすでにある設定は、読み込みません(上書きしない)。",
        "  揃えたいときは、設定画面の「配布設定」→「配布設定を読み込み直す」。", "",
        "管理者パスワードは撹拌した値が入っています(ここから値は読めません)。", "設定.json は手で書き換えず、設定画面から書き出し直してください。", ""].map(String::from));
    lines.join("\n")
}

pub fn remove(local: &Local, password: &str) -> Done {
    need(local, password, "消す")?;
    let dir = &local.boot.facts.dist;
    if dir.exists() {
        std::fs::remove_dir_all(dir).or_else(|e| failed(format!("消せませんでした: {}", error_text(&e, dir))))?;
    }
    log::info(NAME, "配布設定を消しました");
    Ok("配布設定を消しました。この端末の設定はそのままです。".into())
}

/// 当てた項目と、この端末で決めた値なので残した項目
type Taken = (Vec<&'static str>, Vec<&'static str>);

fn apply(local: &Local, bundle: &Bundle, overwrite: bool) -> Result<Taken, Broken> {
    let (mut applied, mut kept) = (Vec::new(), Vec::new());
    local.change(|current| {
        let came = current.get(FROM_DIST).and_then(J::as_object).cloned().unwrap_or_default();
        let same = |a: Option<&J>, b: Option<&J>| a.zip(b).is_some_and(|(a, b)| py_eq(a, b));
        let mut written = Values::new();
        for (key, value) in &bundle.settings {
            let name = label(key).unwrap_or_default();
            let mine = current.get(key);
            if !overwrite && present(mine) {
                let secret = || key == admin::KEY && mine.is_some_and(|m| matches(&py_str(value), &py_str(m)));
                if same(mine, Some(value)) || secret() {
                    continue;
                }
                if !same(came.get(key), mine) {
                    kept.push(name);
                    continue;
                }
            }
            let given = py_str(value);
            let value = if key == admin::KEY && !given.starts_with(admin::SCHEME) { J::from(admin::hashed(&given)) } else { value.clone() };
            current.insert(key.clone(), value.clone());
            written.insert(key.clone(), value);
            applied.push(name);
        }
        let mut remembered: Values = came.iter().filter(|(k, v)| same(current.get(*k), Some(v))).map(|(k, v)| (k.clone(), v.clone())).collect();
        remembered.extend(written);
        if !applied.is_empty() {
            current.insert(APPLIED.into(), json!({"at": now_string()}));
        }
        let changed = !applied.is_empty() || !py_eq(&J::Object(remembered.clone()), &J::Object(came));
        if changed {
            current.insert(FROM_DIST.into(), remembered.into());
        }
        changed
    })?;
    if applied.contains(&LOG_DIR) {
        let _ = local.host.logs(true);
    }
    Ok((applied, kept))
}

/// 起動したとき。その端末に無いものだけ読む。読んだものがあれば true
pub fn on_start(local: &Local) -> bool {
    log::info("launcher", &describe(local));
    let bundle = match read(local) {
        Ok(None) => return false,
        Ok(Some(b)) => b,
        Err(why) => {
            log::warn(NAME, &why);
            return false;
        }
    };
    let (applied, kept) = match apply(local, &bundle, false) {
        Ok(done) => done,
        Err(Broken::Read(e)) => {
            log::warn(NAME, &format!("配布設定を読み込めません: {e}"));
            log::warn(NAME, &format!("配布設定を読み込みませんでした: {NO_SETTINGS}"));
            return false;
        }
        Err(Broken::Write(e)) => {
            log::warn("launcher", &format!("配布設定を読み込めませんでした: {e}"));
            return false;
        }
    };
    if !applied.is_empty() {
        let left = if kept.is_empty() { "なし".into() } else { kept.join(", ") };
        log::info(NAME, &format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {left})", applied.join(", ")));
    }
    if !kept.is_empty() {
        log::info("launcher", &format!("配布設定: この端末で決めた値なので読まなかったもの: {}(揃えるときは設定画面の「配布設定を読み込み直す」)", kept.join("、")));
    }
    !applied.is_empty()
}

/// 設定画面から。すでにあるものも揃える
pub fn reapply(local: &Local, password: &str) -> Done {
    need(local, password, "読み込み直す")?;
    let Some(bundle) = read(local).or_else(failed)? else {
        return Err(("bad_input", "配布設定が置かれていません。".into()));
    };
    let (applied, _) = apply(local, &bundle, true).or_else(|e| match e {
        Broken::Read(e) => {
            log::warn(NAME, &format!("配布設定を読み込めません: {e}"));
            failed(NO_SETTINGS.into())
        }
        Broken::Write(e) => Err(("", e)),
    })?;
    log::info(NAME, &format!("配布設定を読み込み直しました: {}", applied.join(", ")));
    Ok(format!("配布設定を読み込みました({}項目)", applied.len()))
}
