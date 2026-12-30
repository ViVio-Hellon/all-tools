//! 選んだフォルダーへ直接書く(土7。元: `save_out.py`。看板とカレンダーで同じ物)

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use crate::pynum::{digit, strip};
use crate::pyos::{is_held, strerror};

/// 共有フォルダーの返事を待つ長さ・書き終わるのを待つ長さ
pub const REACH: Duration = Duration::from_secs(8);
pub const WRITE: Duration = Duration::from_secs(60);
pub const MAX_DIRS: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub code: &'static str,
    pub message: String,
    pub status: u16,
}

fn refused(code: &'static str, message: impl Into<String>, status: u16) -> Refused {
    Refused { code, message: message.into(), status }
}

/// 別のスレッドで動かし、決めた時間で待つのをやめる
fn within<T: Send + 'static>(wait: Duration, work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(work());
    });
    receive.recv_timeout(wait).unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// Windows の決まった名前(`con` `com1` など)
fn is_reserved(name: &str) -> bool {
    let low = name.split('.').next().unwrap_or("").to_lowercase();
    let numbered = |head: &str| low.strip_prefix(head).is_some_and(|t| { let mut c = t.chars(); c.next().is_some_and(|c| digit(c).is_some()) && c.next().is_none() });
    ["con", "prn", "aux", "nul"].contains(&low.as_str()) || numbered("com") || numbered("lpt")
}

pub fn clean_name(name: &str) -> Result<String, Refused> {
    let swapped: String = name.chars().map(|c| if c < ' ' || r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let text = strip(&swapped).trim_end_matches(['.', ' ']);
    let low = text.to_lowercase();
    if text.is_empty() || text.chars().count() > 150 || is_reserved(text) || !(low.ends_with(".csv") || low.ends_with(".txt")) {
        return Err(refused("bad_name", "この名前のファイルは書けません", 400));
    }
    Ok(text.into())
}

/// 上書きしない。同じ名前があれば `名前 (2).csv` から順に
fn write_new(folder: &Path, name: &str, content: &[u8]) -> io::Result<Option<PathBuf>> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    for number in 1..1000 {
        let target = folder.join(if number == 1 { name.into() } else { format!("{stem} ({number}).{ext}") });
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(content) {
            drop(file);
            let _ = std::fs::remove_file(&target);
            return Err(e);
        }
        return Ok(Some(target));
    }
    Ok(None)
}

/// 書けなかった理由
pub fn reason(folder: &Path, e: &io::Error) -> String {
    let place = folder.display();
    if e.kind() == io::ErrorKind::TimedOut && e.raw_os_error().is_none() {
        return format!("フォルダーから返事がありません(共有フォルダーに届いていないようです): {place}");
    }
    if is_held(e) {
        return format!("このフォルダーに書く権限がありません: {place}");
    }
    let full: &[i32] = if cfg!(windows) { &[39, 112] } else { &[28] };
    if e.raw_os_error().is_some_and(|c| full.contains(&c)) {
        return format!("空き容量が足りません: {place}");
    }
    format!("このフォルダーに書けませんでした: {place}({})", strerror(e))
}

/// この起動で書いたフォルダー(「開く」を許す所)
#[derive(Default)]
pub struct SaveOut(Mutex<HashSet<PathBuf>>);

impl SaveOut {
    pub fn save(&self, folder: &Path, name: &str, content: Vec<u8>, create: bool) -> Result<PathBuf, Refused> {
        let clean = clean_name(name)?;
        if !folder.is_absolute() {
            return Err(refused("no_folder", "フォルダーは C:\\ や \\\\ から始まる形で指定してください", 400));
        }
        let fail = |e: io::Error| refused("not_writable", reason(folder, &e), 409);
        let place = folder.to_path_buf();
        let there = within(REACH, move || {
            if create {
                std::fs::create_dir_all(&place)?;
            }
            Ok(place.is_dir())
        });
        if !there.map_err(fail)? {
            return Err(refused("no_folder", format!("フォルダーが見つからないか、共有フォルダーに届きません: {}", folder.display()), 400));
        }
        let place = folder.to_path_buf();
        let target = within(WRITE, move || write_new(&place, &clean, &content)).map_err(fail)?
            .ok_or_else(|| refused("too_many", "同じ名前のファイルが多すぎます。別のフォルダーを選んでください", 409))?;
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.into());
        Ok(target)
    }

    /// 開いてよいフォルダーか
    pub fn may_open(&self, folder: &Path) -> Result<(), Refused> {
        if self.0.lock().unwrap_or_else(|e| e.into_inner()).contains(folder) {
            return Ok(());
        }
        Err(refused("not_written", "この起動で書いたフォルダーだけ開けます", 403))
    }
}

/// フォルダー選びの1画面
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Folders {
    pub path: String,
    pub parent: String,
    /// (名前, 道)
    pub dirs: Vec<(String, String)>,
    pub message: String,
}

/// 選び始めの場所(ドライブ)
pub fn roots() -> Vec<String> {
    let find = || {
        if cfg!(windows) {
            return Ok(('A'..='Z').map(|c| format!("{c}:\\")).filter(|p| Path::new(p).exists()).collect());
        }
        Ok(std::iter::once("/".to_string()).chain(std::env::var("HOME").ok()).collect())
    };
    within(REACH, find).unwrap_or_default()
}

pub fn folders(text: &str) -> Folders {
    let text = strip(text);
    let mut out = Folders { path: text.into(), ..Default::default() };
    if text.is_empty() {
        return out;
    }
    let path = PathBuf::from(text);
    out.parent = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => ".".into(),
        Some(p) => p.display().to_string(),
        None => String::new(),
    };
    let place = path.clone();
    let read = move || -> io::Result<Vec<(String, String)>> {
        let mut found = Vec::new();
        for e in std::fs::read_dir(&place)? {
            let e = e?;
            if e.path().is_dir() {
                found.push((e.file_name().to_string_lossy().into_owned(), e.path().display().to_string()));
            }
        }
        found.sort_by_key(|(n, _)| n.to_lowercase());
        Ok(found)
    };
    match within(REACH, read) {
        Ok(mut dirs) => {
            if dirs.len() > MAX_DIRS {
                out.message = format!("先頭の {MAX_DIRS} 件だけ出しています");
                dirs.truncate(MAX_DIRS);
            }
            out.dirs = dirs;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            out.message = format!("フォルダーが見つからないか、共有フォルダーに届きません: {}", path.display());
        }
        Err(e) if e.kind() == io::ErrorKind::TimedOut && e.raw_os_error().is_none() => out.message = reason(&path, &e),
        Err(e) => out.message = format!("このフォルダーを開けません: {}({})", path.display(), strerror(&e)),
    }
    out
}
