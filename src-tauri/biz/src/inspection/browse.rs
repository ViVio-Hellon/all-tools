//! フォルダ参照(`/api/fs/list`)。元: `app/services/fs_browse.py`。名前だけを返し、中身は読まない

use std::path::Path;

use serde_json::{json, Value as J};

use crate::pynum::strip;
use crate::pyos::strerror;
use crate::pypath::{parent_text, path_text};

const MAX_ENTRIES: usize = 300;

fn roots() -> Vec<J> {
    let one = |name: &str, path: &str| json!({"name": name, "path": path});
    if cfg!(windows) {
        return ('A'..='Z').map(|c| (format!("{c}:"), format!("{c}:\\"))).filter(|(_, p)| Path::new(p).exists()).map(|(n, p)| one(&n, &p)).collect();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    vec![one("/", "/"), one(&home, &home)]
}

/// pathlib の `suffix`(頭と終わりの `.` は見ない)
pub(crate) fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => &name[i..],
        _ => "",
    }
}

pub fn list(given: &str, extensions: &[String]) -> J {
    let mut out = json!({"path": given, "parent": "", "exists": false, "readable": false, "message": "", "dirs": [],
                         "excel_files": [], "excel_count": 0, "truncated": false, "roots": roots()});
    let text = strip(given).trim_matches('"');
    if text.is_empty() {
        out["message"] = "フォルダを選んでください。".into();
        return out;
    }
    let mut path = path_text(text);
    if Path::new(&path).exists() && !Path::new(&path).is_dir() {
        path = parent_text(&path);
    }
    let up = parent_text(&path);
    out["path"] = path.as_str().into();
    out["parent"] = if up == path { "".into() } else { up.into() };
    let folder = Path::new(&path);
    if !folder.exists() {
        out["message"] = "そのフォルダはこのPCから見えません。".into();
        return out;
    }
    out["exists"] = true.into();
    let mut entries: Vec<(String, std::path::PathBuf)> = match std::fs::read_dir(folder) {
        Ok(list) => list.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect(),
        Err(e) => {
            out["message"] = format!("このフォルダを読めません({})。", strerror(&e)).into();
            return out;
        }
    };
    entries.sort_by_key(|(n, _)| n.to_lowercase());
    out["readable"] = true.into();
    let (mut dirs, mut files, mut cut) = (Vec::new(), Vec::new(), false);
    for (name, at) in entries {
        if dirs.len() + files.len() >= MAX_ENTRIES {
            cut = true;
            break;
        }
        if at.is_dir() {
            dirs.push(json!({"name": name, "path": at.to_string_lossy()}));
        } else if !name.starts_with("~$") {
            let ext = suffix(&name).to_lowercase();
            if extensions.iter().any(|e| ext.strip_prefix('.') == Some(e.to_lowercase().trim_start_matches('.'))) {
                files.push(name);
            }
        }
    }
    let mut message = if dirs.is_empty() && files.is_empty() { "このフォルダは空です。".to_string() } else { String::new() };
    if cut {
        message += &format!("(先頭 {MAX_ENTRIES} 件まで表示しています)");
    }
    out["message"] = message.into();
    out["excel_count"] = files.len().into();
    files.truncate(20);
    out["excel_files"] = files.into();
    out["dirs"] = dirs.into();
    out["truncated"] = cut.into();
    out
}
