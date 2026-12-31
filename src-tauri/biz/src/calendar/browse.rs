//! フォルダ参照(元: `calendar_app/presenters/settings.py` の `browse`)。名前だけを返し、中身は読まない

use std::io;
use std::path::Path;

use serde_json::{json, Value as J};

use super::sources::Places;
use crate::inspection::browse::suffix;
use crate::pynum::strip;
use crate::pyos::error_text;
use crate::pypath::{parent_text, path_text};

const MAX: usize = 300;
/// 取り込み元になるファイル
const KINDS: [&str; 3] = [".sqlite3", ".db", ".csv"];

fn one(name: &str, path: &str) -> J {
    json!({"name": name, "path": path})
}

fn roots(home: &Path) -> Vec<J> {
    if cfg!(windows) {
        return ('C'..='Z').map(|c| (format!("{c}:"), format!("{c}:\\"))).filter(|(_, p)| Path::new(p).exists()).map(|(n, p)| one(&n, &p)).collect();
    }
    vec![one("ホーム", &home.display().to_string()), one("/", "/")]
}

pub fn list(given: &str, places: &Places) -> J {
    let given = strip(given);
    if given.is_empty() {
        return json!({"path": "", "parent": "", "exists": false, "readable": false, "message": "フォルダのパスを入力してください。", "dirs": roots(&places.home), "files": []});
    }
    let mut path = path_text(&places.expand(given).display().to_string());
    if Path::new(&path).is_file() {
        path = parent_text(&path);
    }
    let up = parent_text(&path);
    let answer = |exists: bool, readable: bool, message: String, dirs: Vec<J>, files: Vec<J>| json!({
        "path": path, "parent": if up == path { "" } else { &up }, "exists": exists, "readable": readable, "message": message, "dirs": dirs, "files": files});
    let folder = Path::new(&path);
    if !folder.exists() {
        return answer(false, false, format!("見つかりません: {path}"), vec![], vec![]);
    }
    let mut names: Vec<String> = match std::fs::read_dir(folder).and_then(|list| list.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()) {
        Ok(names) => names,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return answer(true, false, format!("読み取りの権限がありません: {path}"), vec![], vec![]),
        Err(e) => return answer(true, false, format!("開けません: {}", error_text(&e, folder)), vec![], vec![]),
    };
    names.sort_by_key(|n| n.to_lowercase());
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for name in names {
        if dirs.len() + files.len() >= MAX {
            break;
        }
        let at = folder.join(&name);
        let Ok(what) = std::fs::metadata(&at) else { continue };
        let shown = one(&name, &at.display().to_string());
        if what.is_dir() {
            dirs.push(shown);
        } else if KINDS.contains(&suffix(&name).to_lowercase().as_str()) {
            files.push(shown);
        }
    }
    let message = if files.is_empty() { "このフォルダに取り込み元(.sqlite3/.db)はありません。" } else { "" };
    answer(true, true, message.into(), dirs, files)
}
