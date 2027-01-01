//! この端末・共有のどこに何があるか(元: `presenters/storage.py`)と、フォルダを選ぶ窓(元: `presenters/fs_browse.py`)

use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Local};
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::text;
use crate::pynum::strip;
use crate::pyos::{abspath, error_text, file_name};
use crate::pypath::{parent_text, path_text, splitext};
use crate::source_db::SUFFIXES;

/// 設定の画面の、動かない中身。見本は `日8_画面_場所の字.json`
pub static TEXTS: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../texts/nippou_settings.json")).unwrap_or_default());
const OUTPUT: &str = "集計CSV・印刷用HTML(既定の出力先)";
const NOT_SET: &str = "(決めていません ── 出しません)";
/// 窓に出す数の上限
const MAX_ENTRIES: usize = 300;

pub fn each<'a>(v: &'a J, name: &str) -> impl Iterator<Item = &'a J> {
    v[name].as_array().into_iter().flatten()
}

fn size_text(n: u64) -> String {
    let n = n as f64;
    if n < 1024.0 { format!("{n} B") } else if n < 1024.0 * 1024.0 { format!("{:.0} KB", n / 1024.0) } else { format!("{:.1} MB", n / 1024.0 / 1024.0) }
}

/// あるか・大きさ・いつ変わったか
fn look(path: &Path) -> std::io::Result<(bool, bool, String, String)> {
    let at = |m: &std::fs::Metadata| m.modified().map(|t| DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M").to_string());
    if path.is_file() {
        let m = std::fs::metadata(path)?;
        return Ok((true, false, size_text(m.len()), at(&m)?));
    }
    if !path.is_dir() {
        return Ok((false, false, String::new(), String::new()));
    }
    let (mut count, mut total, mut newest) = (0, 0, None::<std::fs::Metadata>);
    for entry in std::fs::read_dir(path)? {
        let Ok(m) = std::fs::metadata(entry?.path()) else { continue };
        if m.is_file() {
            (count, total) = (count + 1, total + m.len());
            if newest.as_ref().is_none_or(|n| n.modified().ok() < m.modified().ok()) {
                newest = Some(m);
            }
        }
    }
    Ok((true, true, if count > 0 { format!("{count}件 / {}", size_text(total)) } else { "空".into() }, newest.as_ref().map(at).transpose()?.unwrap_or_default()))
}

/// 近道をほどいた道。無い所は、ある所までほどく
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => real(dir).join(name),
        _ => path.into(),
    })
}

fn place(about: &J, path: Option<&Path>, roots: &[PathBuf]) -> J {
    let found = path.map(look).transpose().unwrap_or_default().unwrap_or_default();
    json!({
        "label": about["label"], "path": path.map_or_else(|| NOT_SET.into(), |p| p.display().to_string()), "holds": about["holds"], "note": about["note"], "important": about["important"] == true,
        "exists": found.0, "is_dir": found.1, "size": found.2, "updated": found.3, "local_now": path.is_some_and(|p| roots.iter().any(|r| real(&abspath(p)).starts_with(r)))})
}

pub fn view(conf: &Conf) -> J {
    let own = [conf.sqlite_path(), conf.user.path().into(), conf.copies(), conf.vc_snapshot(), conf.default_report_dir(), conf.dist.terminal_sound_dir.clone(), conf.default_log_dir(), conf.local.join("runtime").join("nippou.lock")];
    let chosen = conf.user.load_all().get("report_output_dir").and_then(J::as_str).is_some_and(|t| !strip(t).is_empty());
    let local: Vec<J> = each(&TEXTS, "local").zip(&own).map(|(about, path)| {
        let mut one = place(about, Some(path), &[]);
        if chosen && text(about, "label") == OUTPUT {
            one["note"] = format!("いまはここへは出していません ── 出力先は参照設定で {} に決めてあります", conf.report_dir().display()).into();
        }
        one
    }).collect();
    let others = [
        Some(conf.access_db()), Some(conf.backup_root()), Some(conf.standard_db()), Some(conf.wip_dir()), conf.coil_paths().into_iter().next(), conf.wip_dir2(), Some(conf.material_dir()), Some(conf.transmission_dir()),
        Some(conf.vc_master()), Some(conf.line_target()), Some(conf.stop_reason_csv()), Some(conf.monthly_dir()), Some(conf.report_dir()), conf.report_dir2(), Some(conf.sound_dir()),
    ];
    let roots = [real(&abspath(&conf.local)), real(&abspath(&conf.app_home()))];
    let shared: Vec<J> = each(&TEXTS, "shared").zip(&others).map(|(about, path)| place(about, path.as_deref(), &roots)).collect();
    json!({"local_root": conf.local.display().to_string(), "local": local, "shared": shared})
}

// ---------------------------------------------------------------- フォルダを選ぶ窓
fn drives() -> Vec<J> {
    if cfg!(windows) {
        ('A'..='Z').filter(|c| Path::new(&format!("{c}:\\")).is_dir()).map(|c| json!({"name": format!("{c}:"), "path": format!("{c}:\\")})).collect()
    } else {
        vec![json!({"name": "/", "path": "/"})]
    }
}

/// 上から順の、道の切れ目
fn crumbs(target: &Path) -> Vec<J> {
    let (mut here, mut out) = (PathBuf::new(), Vec::new());
    for part in target.components() {
        here.push(part);
        if matches!(part, Component::Prefix(_)) && target.has_root() {
            continue;
        }
        let name = match part { Component::RootDir => here.display().to_string(), p => p.as_os_str().to_string_lossy().into_owned() };
        let short = name.trim_end_matches(['\\', '/']);
        out.push(json!({"name": if short.is_empty() { here.display().to_string() } else { short.into() }, "path": here.display().to_string()}));
    }
    out
}

pub fn browse(conf: &Conf, given: &str) -> J {
    let raw = strip(given).trim_matches('"');
    let target = if raw.is_empty() { path_text(&conf.app.to_string_lossy()).into() } else { conf.expand(raw) };
    let shown = target.display().to_string();
    let parent = Some(parent_text(&shown)).filter(|p| *p != shown).unwrap_or_default();
    let (mut dirs, mut files, mut truncated, mut error) = (Vec::new(), Vec::new(), false, String::new());
    let exists = target.is_dir();
    if exists {
        match std::fs::read_dir(&target) {
            Ok(all) => {
                let mut all: Vec<(String, PathBuf)> = all.flatten().map(|e| e.path()).map(|p| (file_name(&p), p)).collect();
                all.sort_by_key(|e| e.0.to_lowercase());
                for (name, path) in all {
                    if dirs.len() + files.len() >= MAX_ENTRIES {
                        truncated = true;
                        break;
                    }
                    if path.is_dir() {
                        dirs.push(name);
                    } else if SUFFIXES.iter().chain(&[".accdb", ".mdb"]).any(|s| *s == splitext(&name).1.to_lowercase()) {
                        files.push(json!({"name": name, "size": std::fs::metadata(&path).map_or(0, |m| m.len())}));
                    }
                }
            }
            Err(e) => error = error_text(&e, &target),
        }
    } else {
        error = "フォルダがありません".into();
    }
    json!({"path": shown, "exists": exists, "parent": parent, "dirs": dirs, "files": files, "truncated": truncated, "error": error, "crumbs": crumbs(&target), "drives": drives()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 大きさの書き方() {
        let all = [(0, "0 B"), (1023, "1023 B"), (1024, "1 KB"), (2560, "2 KB"), (1024 * 1024 - 1, "1024 KB"), (1024 * 1024, "1.0 MB"), (1024 * 1024 * 3 / 2, "1.5 MB")];
        assert_eq!(all.map(|(n, _)| size_text(n)), all.map(|(_, t)| t.to_string()));
    }
}
