//! 道(フォルダ・ファイルの場所)の文字を Python の `os.path`・`pathlib` と同じ決まりで扱う。
//! 設定に残る文字・控えの比べ・画面に出す場所が、Python と1文字も違わないように

use std::io;
use std::path::Path;

use crate::pyos;

/// 頭(`C:\`・`\\サーバ\共有\`・`/`)と残り。`win` の決まりは Windows の `ntpath.splitroot`
fn split_root(text: &str, win: bool) -> (String, String) {
    if !win {
        let n = text.len() - text.trim_start_matches('/').len();
        return match n {
            0 => (String::new(), text.into()),
            2 => ("//".into(), text[2..].into()),
            _ => ("/".into(), text[n..].into()),
        };
    }
    let t = text.replace('/', "\\");
    if let Some(rest) = t.strip_prefix("\\\\") {
        let mut cut = rest.match_indices('\\').map(|(i, _)| i);
        return match (cut.next(), cut.next()) {
            (Some(_), Some(b)) => (t[..b + 3].into(), t[b + 3..].into()),
            _ => (t.clone(), String::new()),
        };
    }
    let b = t.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        let n = if b.get(2) == Some(&b'\\') { 3 } else { 2 };
        return (t[..n].into(), t[n..].into());
    }
    match t.strip_prefix('\\') {
        Some(rest) => ("\\".into(), rest.into()),
        None => (String::new(), t),
    }
}

fn norm(text: &str, win: bool) -> String {
    if text.is_empty() {
        return ".".into();
    }
    let sep = if win { "\\" } else { "/" };
    let (root, rest) = split_root(text, win);
    let rooted = root.ends_with(sep);
    let mut parts: Vec<&str> = Vec::new();
    for p in rest.split(sep) {
        match p {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            ".." if rooted => {}
            _ => parts.push(p),
        }
    }
    let out = format!("{root}{}", parts.join(sep));
    if out.is_empty() { ".".into() } else { out }
}

/// `os.path.normpath`
pub fn normpath(text: &str) -> String {
    norm(text, cfg!(windows))
}

/// `os.path.normcase`
pub fn normcase(text: &str) -> String {
    if cfg!(windows) { text.replace('/', "\\").to_lowercase() } else { text.into() }
}

/// 同じ場所を指す文字か(`normcase(normpath())` で比べる)
pub fn fold(text: &str) -> String {
    normcase(&normpath(text))
}

fn pure(text: &str, win: bool) -> String {
    let sep = if win { "\\" } else { "/" };
    let (root, rest) = split_root(text, win);
    let parts: Vec<&str> = rest.split(sep).filter(|p| !p.is_empty() && *p != ".").collect();
    // 共有の根(`\\サーバ\共有`)は、pathlib では終わりに区切りが付く
    let root = if win && root.starts_with("\\\\") && !root.ends_with('\\') && root[2..].contains('\\') { root + "\\" } else { root };
    let out = format!("{root}{}", parts.join(sep));
    if out.is_empty() { ".".into() } else { out }
}

/// `str(Path(text))`
pub fn path_text(text: &str) -> String {
    pure(text, cfg!(windows))
}

/// `str(Path(text).parent)`。これ以上上が無ければ同じもの
pub fn parent_text(path: &str) -> String {
    let win = cfg!(windows);
    let sep = if win { "\\" } else { "/" };
    let (root, rest) = split_root(path, win);
    match rest.rsplit_once(sep) {
        Some((up, _)) => format!("{root}{up}"),
        None if rest.is_empty() || !root.is_empty() => if root.is_empty() { path.into() } else { root },
        None => ".".into(),
    }
}

/// `os.path.join`(後ろが頭から始まる道でないとき)
pub fn join(base: &str, name: &str) -> String {
    Path::new(base).join(name).to_string_lossy().into_owned()
}

/// `os.path.splitext`(頭の `.` は拡張子と見ない)。拡張子は `.` 付き
pub fn splitext(name: &str) -> (&str, &str) {
    let lead = name.len() - name.trim_start_matches('.').len();
    match name[lead..].rfind('.') {
        Some(i) if i > 0 => name.split_at(lead + i),
        _ => (name, ""),
    }
}

/// **無いと確かめられた**か。いちばん近い在る親を一覧でき、次の名前がその中に無いときだけ真
/// (Windows は共有に届かないときも「見つからない」と答えるので、それだけでは決めない)
pub fn confirmed_missing(path: &Path) -> bool {
    let mut child = pyos::abspath(path);
    loop {
        let Some(parent) = child.parent().map(Path::to_path_buf) else {
            return false;
        };
        match std::fs::read_dir(&parent) {
            Ok(names) => {
                let want = normcase(&pyos::file_name(&child));
                let mut names = names;
                return names.all(|n| n.is_ok_and(|n| normcase(&n.file_name().to_string_lossy()) != want));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => child = parent,
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右は Python 3.12 の `ntpath` / `posixpath` / `PureWindowsPath` の答え
    #[test]
    fn 道の文字() {
        for (text, want) in [("\\\\s\\k\\\\a\\\\b\\", "\\\\s\\k\\a\\b"), ("C:/a/../b/", "C:\\b"), ("C:\\", "C:\\"), ("C:\\..\\a", "C:\\a"),
                             ("a\\..", "."), ("\\\\s\\k", "\\\\s\\k"), ("..\\a", "..\\a"), ("C:a\\.\\b", "C:a\\b")] {
            assert_eq!(norm(text, true), want, "{text}");
        }
        for (text, want) in [("//a//b/", "//a/b"), ("///a", "/a"), ("/../a", "/a"), ("a/./b/..", "a"), ("", ".")] {
            assert_eq!(norm(text, false), want, "{text}");
        }
        for (text, want) in [("\\\\s\\k", "\\\\s\\k\\"), ("C:/a//b/", "C:\\a\\b"), ("C:\\a\\..\\b", "C:\\a\\..\\b"), ("", ".")] {
            assert_eq!(pure(text, true), want, "{text}");
        }
        assert_eq!(splitext("a.b.xlsx"), ("a.b", ".xlsx"));
        assert_eq!(splitext(".xlsx"), (".xlsx", ""));
        assert_eq!(splitext("..a.x"), ("..a", ".x"));
        assert_eq!(splitext("a."), ("a", "."));
    }

    #[test]
    fn 無いと確かめる() {
        let dir = std::env::temp_dir().join(format!("biz_missing_{}", pyos::unique()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("在る"), "").unwrap();
        assert!(confirmed_missing(&dir.join("無い").join("奥")));
        assert!(!confirmed_missing(&dir.join("在る")));
        assert!(!confirmed_missing(&dir.join("在る").join("奥")), "ファイルの下は一覧できない = 確かめられない");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
