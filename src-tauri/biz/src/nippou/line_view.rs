//! ほかのラインの実績を見る(元: `services/line_view.py`)。選べるのは、アクセス権限の管理者だけ

use serde_json::{json, Value as J};

use super::conf::{Conf, BACKUP_FILE};
use super::rights::Rights;
use super::shared_reports::table_name;
use super::work::decided;
use crate::line_names::{label, DEFINITIONS};
use crate::pynum::strip;

/// 控えの道の、ラインのフォルダの名前
fn folder(line: &str) -> String {
    table_name("{line}", line)
}

pub fn path_for(conf: &Conf, line: &str) -> std::path::PathBuf {
    conf.backup_root().join(folder(line)).join(BACKUP_FILE)
}

/// 控えのあるライン。決まった順、知らないものは後ろに名前順
pub fn lines_available(conf: &Conf) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(conf.backup_root()).into_iter().flatten().flatten()
        .filter(|d| d.path().join(BACKUP_FILE).exists()).map(|d| d.file_name().to_string_lossy().into_owned()).collect();
    found.sort();
    let known: Vec<String> = DEFINITIONS.iter().map(|d| d.official.to_string()).filter(|l| found.contains(&folder(l))).collect();
    found.retain(|f| known.iter().all(|k| folder(k) != *f));
    known.into_iter().chain(found).collect()
}

pub fn choices(own: &str, conf: &Conf, rights: &Rights) -> J {
    let shown = rights.is_admin();
    let mut lines = if shown { lines_available(conf) } else { Vec::new() };
    if shown && !own.is_empty() && !lines.iter().any(|l| l == own) {
        lines.insert(0, own.into());
    }
    json!({"shown": shown, "line": own, "lines": lines.iter().map(|l| json!({"code": l, "label": label(l, "")})).collect::<Vec<_>>()})
}

/// 頼まれたラインのうち、見てよいもの
pub fn resolve(asked: &str, own: &str, rights: &Rights) -> String {
    Some(strip(asked)).filter(|t| !t.is_empty() && rights.is_admin()).unwrap_or(own).into()
}

/// 手元DB を読むか(そうでなければ控え)
pub fn reads_local(line: &str, own: &str, conf: &Conf, rights: &Rights) -> bool {
    line == own && (decided(conf) || !rights.is_admin())
}
