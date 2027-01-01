//! フォルダ参照(元: `kanban/presenters/fs_browse.py`)。名前だけを返し、中身は読まない

use std::path::Path;

use serde_json::{json, Value as J};

use super::NAME;
use crate::inspection::browse::suffix;
use crate::log;
use crate::pynum::strip;
use crate::pyos::{error_text, file_name, is_missing, strerror};
use crate::pypath::{parent_text, path_text};

const MAX: usize = 300;

fn entry(name: &str, path: &str, is_dir: bool, legacy: bool) -> J {
    json!({"name": name, "path": path, "is_dir": is_dir, "legacy": legacy})
}

fn roots() -> Vec<J> {
    if cfg!(windows) {
        return ('A'..='Z').map(|c| (format!("{c}:"), format!("{c}:\\"))).filter(|(_, p)| Path::new(p).exists()).map(|(n, p)| entry(&n, &p, true, false)).collect();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    ["/", &home].map(|p| entry(p, p, true, false)).into()
}

pub fn list(given: &str) -> J {
    let mut view = json!({"path": given, "parent": "", "exists": false, "readable": false, "message": "", "dirs": [], "files": [], "truncated": false, "roots": roots(), "picked": ""});
    let text = strip(given);
    if text.is_empty() {
        view["message"] = "フォルダを選んでください。".into();
        return view;
    }
    let mut path = path_text(text);
    if Path::new(&path).is_file() {
        view["picked"] = file_name(Path::new(&path)).into();
        path = parent_text(&path);
    }
    let up = parent_text(&path);
    view["path"] = path.as_str().into();
    view["parent"] = if up == path { "" } else { &up }.into();
    let folder = Path::new(&path);
    let there = std::fs::metadata(folder);
    view["message"] = match &there {
        Ok(m) if m.is_dir() => J::Null,
        Ok(_) => "フォルダではありません。".into(),
        Err(e) if is_missing(e) => "そのフォルダはこの PC から見えません。".into(),
        Err(e) => format!("このパスを確認できません({})。", strerror(e)).into(),
    };
    view["exists"] = there.is_ok().into();
    if !view["message"].is_null() {
        return view;
    }
    let mut names: Vec<String> = match std::fs::read_dir(folder).and_then(|list| list.map(|e| Ok(e?.file_name().to_string_lossy().into_owned())).collect()) {
        Ok(names) => names,
        Err(e) => {
            log::info(NAME, &format!("フォルダを読めません({path}): {}", error_text(&e, folder)));
            view["message"] = format!("このフォルダを読めません({})。", strerror(&e)).into();
            return view;
        }
    };
    names.sort_by_key(|n| n.to_lowercase());
    let (mut dirs, mut files, mut more) = (Vec::new(), Vec::new(), false);
    for name in names {
        if dirs.len() + files.len() >= MAX {
            more = true;
            break;
        }
        let at = folder.join(&name);
        let shown = at.display().to_string();
        if at.is_dir() {
            dirs.push(entry(&name, &shown, true, false));
        } else {
            match suffix(&name).to_lowercase().as_str() {
                ".sqlite3" | ".db" => files.push(entry(&name, &shown, false, false)),
                // 変換前の Access ファイル。選べないが、あることは見せる
                ".accdb" | ".mdb" => files.push(entry(&name, &shown, false, true)),
                _ => {}
            }
        }
    }
    let usable = files.iter().filter(|f| f["legacy"] == false).count();
    let mut message = match (usable, files.len(), dirs.len()) {
        (0, 0, 0) => "このフォルダは空です。".into(),
        (0, 0, _) => "このフォルダに共有DBはありません。".into(),
        (0, n, _) => format!("変換前の Access ファイルが {n} 件あります。tools/accdb_to_sqlite.py で変換してください。"),
        (n, _, _) => format!("共有DB {n} 件が見つかりました。"),
    };
    if more {
        message += &format!("(先頭 {MAX} 件まで表示しています)");
    }
    view["readable"] = true.into();
    view["truncated"] = more.into();
    view["message"] = message.into();
    view["dirs"] = dirs.into();
    view["files"] = files.into();
    view
}
