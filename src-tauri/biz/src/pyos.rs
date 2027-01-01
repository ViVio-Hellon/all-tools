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
