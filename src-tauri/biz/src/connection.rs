//! 手元DB・共有DB の開き方(土3。元: `tools/nippou/nippou/db/connection.py`)。
//!
//! - **読めない ≠ 無い。** 一覧まで見て、無いと確かめられたときだけ「無い」。確かめられなければ断る
//! - 0 バイトのファイルは、書きかけか切れた共有なので断る
//! - 壊れた手元DB は消さずに脇へよける

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::pyos::{self, file_name, with_suffix};
use crate::pystr::casefold;
use crate::source_db::SIDECARS;
use crate::sqlite_toolkit::{enable_wal, error_text};

pub const RETRY_LATER: &str = "少しして自動でやり直します";
const BUSY: Duration = Duration::from_secs(10);

/// 開けなかった理由
#[derive(Debug)]
pub enum OpenError {
    /// 共有フォルダを読めない(無いとは言い切れない)。少し待ってやり直す
    Unreadable(String),
    /// 無い・開けない
    Refused(String),
    Sqlite(rusqlite::Error),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(t) | Self::Refused(t) => f.write_str(t),
            Self::Sqlite(e) => f.write_str(&error_text(e)),
        }
    }
}

impl From<rusqlite::Error> for OpenError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

fn unreadable(path: &Path, why: &str) -> OpenError {
    OpenError::Unreadable(format!("共有フォルダを読めませんでした: {}({why})。{RETRY_LATER}", path.display()))
}

/// 手元DB を開く。`prepare` は表を揃える仕事(ツールごと)
pub fn connect(db_path: &Path, prepare: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Result<Connection, OpenError> {
    if let Some(dir) = db_path.parent() {
        pyos::make_dirs(dir).map_err(OpenError::Refused)?;
    }
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(BUSY)?;
    enable_wal(&conn);
    conn.pragma_update(None, "foreign_keys", 1)?;
    prepare(&conn)?;
    Ok(conn)
}

/// ファイルが壊れているときのエラーか(混んでいる・表が無い などの、待つか直せば通るものは違う)
pub fn is_broken_db_error(e: &rusqlite::Error) -> bool {
    let rusqlite::Error::SqliteFailure(f, _) = e else {
        return false;
    };
    !matches!(f.code, ErrorCode::Unknown | ErrorCode::PermissionDenied | ErrorCode::OperationAborted | ErrorCode::DatabaseBusy
        | ErrorCode::DatabaseLocked | ErrorCode::OutOfMemory | ErrorCode::ReadOnly | ErrorCode::OperationInterrupted
        | ErrorCode::SystemIoFailure | ErrorCode::DiskFull | ErrorCode::CannotOpen | ErrorCode::FileLockingProtocolFailed
        | ErrorCode::SchemaChanged | ErrorCode::ApiMisuse | ErrorCode::ParameterOutOfRange)
}

/// 壊れた手元DB を脇へよける。よけた先を返す
pub fn set_aside_broken(db_path: &Path) -> io::Result<PathBuf> {
    let now = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let target = db_path.with_file_name(format!("{}.broken-{now}", file_name(db_path)));
    std::fs::rename(db_path, &target)?;
    for extra in SIDECARS {
        let side = with_suffix(db_path, extra);
        if side.exists() {
            std::fs::rename(side, with_suffix(&target, extra))?;
        }
    }
    Ok(target)
}

/// ある = true / 無いと確かめた = false / 確かめられない = 断る
pub fn file_state(target: &Path) -> Result<bool, OpenError> {
    match std::fs::metadata(target) {
        Ok(_) => return Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(unreadable(target, &pyos::error_text(&e, target))),
    }
    let mut child = target;
    let mut folder = target.parent().unwrap_or(target);
    loop {
        let here = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
        let listed: io::Result<Vec<_>> = std::fs::read_dir(here).and_then(|d| d.map(|e| e.map(|e| e.file_name())).collect());
        match listed {
            Ok(names) => {
                let wanted = casefold(&file_name(child));
                if names.iter().any(|n| casefold(&n.to_string_lossy()) == wanted) {
                    // もう開けるなら、「無い」と見たあとに別の端末が作ったもの
                    return if std::fs::metadata(target).is_ok() { Ok(true) } else { Err(unreadable(target, "一覧には出ているのに開けません")) };
                }
                return Ok(false);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => match folder.parent() {
                Some(up) => (child, folder) = (folder, up),
                None => return Err(unreadable(folder, &pyos::error_text(&e, folder))),
            },
            Err(e) => return Err(unreadable(folder, &pyos::error_text(&e, folder))),
        }
    }
}

/// 読み書きで開く。`create` でなければ、無いファイルを作らない。
/// `base` は、その下のフォルダーなら作ってよい場所
pub fn open_rw(path: &Path, create: bool, base: Option<&Path>, timeout: Duration) -> Result<Connection, OpenError> {
    if !file_state(path)? {
        if !create {
            return Err(OpenError::Refused(format!("{} がありません: {}", file_name(path), path.display())));
        }
        let dir = path.parent().unwrap_or(Path::new(""));
        if !dir.is_dir() {
            if !base.is_some_and(|top| top.is_dir() && dir != top && dir.starts_with(top)) {
                return Err(OpenError::Refused(format!("置き場所のフォルダがありません: {}", dir.display())));
            }
            pyos::make_dirs(dir).map_err(OpenError::Refused)?;
        }
        create_new(path)?;
        return open_rw(path, false, None, timeout);
    }
    let size = std::fs::metadata(path).map_err(|e| unreadable(path, &pyos::error_text(&e, path)))?.len();
    if size == 0 {
        return Err(unreadable(path, "ファイルの中身が空(0バイト)です"));
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(timeout)?;
    Ok(conn)
}

/// 空の DB を別名で作ってから、**まだ無いときだけ**その名前にする(2台が同時に作っても片方が勝つ)
fn create_new(path: &Path) -> Result<(), OpenError> {
    let tmp = path.with_file_name(format!(".{}.{}.creating", file_name(path), pyos::unique()));
    let made = Connection::open(&tmp).and_then(|c| c.execute_batch("VACUUM")).map_err(OpenError::from).and_then(|()| {
        match put_if_absent(&tmp, path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            other => other.map_err(|e| OpenError::Refused(pyos::error_text(&e, path))),
        }
    });
    let _ = std::fs::remove_file(&tmp);
    made
}

#[cfg(not(windows))]
pub(crate) fn put_if_absent(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)
}

/// Windows の `std::fs::rename` は上書きしてしまうので、上書きしない `MoveFileW` を使う(Python の `os.rename` と同じ)
#[cfg(windows)]
pub(crate) fn put_if_absent(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: どちらも 0 で終わる UTF-16 の文字列で、呼び出しのあいだ生きている
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// 読むだけで開く。WAL の DB は付き添いが要るので、読み書きで開いてから書けないようにする
pub fn connect_readonly(path: &Path, timeout: Duration) -> Result<Connection, OpenError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(timeout)?;
    let wal = conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).is_ok_and(|m| m.eq_ignore_ascii_case("wal"));
    if !wal {
        return Ok(conn);
    }
    drop(conn);
    let conn = open_rw(path, false, None, timeout)?;
    conn.pragma_update(None, "query_only", 1)?;
    Ok(conn)
}
