//! ファイルの扱いを Python と同じにする小さな道具(道・行の終わり・エラーの文・置き換え)

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// 名前の後ろに足した道(`x.db` → `x.db-wal`)
pub fn with_suffix(path: &Path, extra: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(extra);
    s.into()
}

/// Python の `Path(text)`(区切りをその PC の字にし、終わりの区切りを落とす)
pub fn plain(text: &str) -> PathBuf {
    Path::new(text).components().collect()
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// 絶対の道。`..` は文字の上でたたむ(共有には問い合わせない)。Python の `os.path.abspath`
pub fn abspath(path: &Path) -> PathBuf {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// 開かれていて書けない(Windows の共有違反 32・33 も。Python はどれも PermissionError にする)
pub fn is_held(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))
}

/// 無い(Python の `exists()` が偽になる失敗)
pub fn is_missing(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Python の `str(OSError)`(`[Errno 13] Permission denied: '道'`)
pub fn error_text(e: &io::Error, path: &Path) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    let label = if cfg!(windows) { "WinError" } else { "Errno" };
    let path = path.display().to_string();
    format!("[{label} {code}] {}: '{}'", strerror(e), if cfg!(windows) { path.replace('\\', "\\\\") } else { path })
}

/// C の `errno`(Python の `open()` の失敗は、Windows でもこの番号と英語の文になる)
pub fn errno(e: &io::Error) -> i32 {
    let code = e.raw_os_error().unwrap_or(0);
    if !cfg!(windows) {
        return code;
    }
    match code {
        2 | 3 | 15 | 53 | 67 | 161 | 206 => 2,
        4 => 24,
        5 | 16 | 19..=36 | 65 | 82 | 83 | 108 | 132 | 158 | 167 => 13,
        6 | 114 | 130 => 9,
        8 | 9 | 14 => 12,
        17 => 18,
        80 | 183 => 17,
        112 => 28,
        145 => 41,
        _ => 22,
    }
}

/// `open()` の失敗の `exc.strerror`
pub fn open_strerror(e: &io::Error) -> String {
    if !cfg!(windows) || e.raw_os_error().is_none() {
        return strerror(e);
    }
    match errno(e) {
        2 => "No such file or directory",
        9 => "Bad file descriptor",
        12 => "Not enough space",
        13 => "Permission denied",
        17 => "File exists",
        18 => "Improper link",
        24 => "Too many open files",
        28 => "No space left on device",
        41 => "Directory not empty",
        _ => "Invalid argument",
    }.into()
}

/// `open()` の失敗の `str(exc)`。Windows でも `[Errno 13] Permission denied: '道'` の形(名前の付け替え・フォルダ作りは `error_text`)
pub fn open_text(e: &io::Error, path: &Path) -> String {
    if !cfg!(windows) || e.raw_os_error().is_none() {
        return error_text(e, path);
    }
    format!("[Errno {}] {}: '{}'", errno(e), open_strerror(e), path.display().to_string().replace('\\', "\\\\"))
}

/// Python の `os.makedirs(exist_ok=True)`。途中がファイルのときの断りも同じ(`create_dir_all` は親を作ろうとして別の断りになる)
pub fn makedirs(dir: &Path) -> io::Result<()> {
    if let Some(up) = dir.parent().filter(|up| !up.as_os_str().is_empty() && !up.exists()) {
        match makedirs(up) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    std::fs::create_dir(dir).or_else(|e| if dir.is_dir() { Ok(()) } else { Err(e) })
}

/// フォルダを、親ごと作る(Python の `mkdir(parents=True, exist_ok=True)`)。断りには、**止まった所のフォルダ**が出る
pub fn make_dirs(dir: &Path) -> Result<(), String> {
    let made = match std::fs::create_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && dir.parent().is_some_and(|up| !up.as_os_str().is_empty() && up != dir) => {
            make_dirs(dir.parent().unwrap_or(dir))?;
            std::fs::create_dir(dir)
        }
        made => made,
    };
    made.or_else(|e| if dir.is_dir() { Ok(()) } else { Err(error_text(&e, dir)) })
}

/// Python の `exc.strerror`
pub fn strerror(e: &io::Error) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or(&text);
    if cfg!(windows) { text.trim_end_matches(|c: char| c <= ' ' || c == '.').into() } else { text.into() }
}

/// 行の終わりをその PC の形にする(Python の文字の書き込み。Windows は CRLF)
pub fn os_text(text: &str) -> String {
    if cfg!(windows) { text.replace('\n', "\r\n") } else { text.into() }
}

/// Python の `read_text`(行の終わりを \n にそろえる)。UTF-8 でなければ `InvalidData`
pub fn read_text(path: &Path) -> io::Result<String> {
    Ok(std::fs::read_to_string(path)?.replace("\r\n", "\n").replace('\r', "\n"))
}

/// 書いて、ディスクまで届かせる
pub fn write_synced(path: &Path, text: &str) -> io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(os_text(text).as_bytes())?;
    f.sync_all()
}

/// 置き換え。ほかが開いているあいだだけ、待ってやり直す
pub fn replace(from: &Path, to: &Path, tries: u32, wait: Duration) -> io::Result<()> {
    let mut left = tries;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if is_held(&e) && left > 1 => {
                left -= 1;
                std::thread::sleep(wait);
            }
            other => return other,
        }
    }
}

/// 無ければ作らずに成功(Python の `unlink(missing_ok=True)`)
pub fn unlink(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// この PC の名前(Python の `platform.node()`)
pub fn host_name() -> String {
    let read = |p: &str| std::fs::read_to_string(p).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    std::env::var("COMPUTERNAME").ok().filter(|t| !t.is_empty()).or_else(|| read("/proc/sys/kernel/hostname")).unwrap_or_default()
}

/// Python の `getpass.getuser()`。分からなければ `None`
pub fn user_name() -> Option<String> {
    let named = ["LOGNAME", "USER", "LNAME", "USERNAME"].iter().find_map(|n| std::env::var(n).ok().filter(|t| !t.is_empty()));
    #[cfg(unix)]
    let named = named.or_else(|| {
        let id = std::fs::read_to_string("/proc/self/status").ok()?.lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next().map(String::from))?;
        std::fs::read_to_string("/etc/passwd").ok()?.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|p| p.get(2) == Some(&id.as_str())).map(|p| p[0].to_string())
    });
    named
}

/// この PC の中で重ならない字
pub fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}.{nanos:x}.{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn 開けないときの文はpythonと同じ() {
        let at = Path::new("C:\\置き場\\x.json");
        let say = |code| open_text(&io::Error::from_raw_os_error(code), at);
        assert_eq!(say(5), "[Errno 13] Permission denied: 'C:\\\\置き場\\\\x.json'");
        assert_eq!(say(32), say(5), "ほかが開いている");
        assert_eq!(say(3), "[Errno 2] No such file or directory: 'C:\\\\置き場\\\\x.json'");
        assert!(error_text(&io::Error::from_raw_os_error(5), at).starts_with("[WinError 5] "), "名前の付け替えなどは Windows の番号のまま");
    }

    #[test]
    fn 途中がファイルなら_makedirs_はその下を作れない断りになる() {
        let dir = std::env::temp_dir().join(format!("alltools_makedirs_{}", std::process::id()));
        makedirs(&dir.join("あ").join("い")).unwrap();
        makedirs(&dir.join("あ").join("い")).unwrap();
        std::fs::write(dir.join("紙"), "").unwrap();
        let code = makedirs(&dir.join("紙").join("中")).unwrap_err().raw_os_error();
        assert_eq!(code, Some(if cfg!(windows) { 3 } else { 20 }));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
