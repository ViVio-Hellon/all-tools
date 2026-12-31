//! 共有DB(看板マスタ・看板履歴)の読み方(元: `kanban/db/shared.py`)。
//!
//! 共有のファイルは直接開かず、手元へ写してから読む。写しは上書きせず、写すたびに新しい名前で作る。
//! 名前の頭は Python と変える(古い写しの片付けで、相手がいま使っている写しを消さないため)

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags};
use sha1::{Digest, Sha1};

use crate::log;
use crate::pynum::Value;
use crate::pyos::{self, file_name, with_suffix};
use crate::source_db::{do_copy, SIDECARS, TABLES};
use crate::sqlite_toolkit::{error_text, select_text, Row};

const NAME: &str = "kanban.db.shared";
/// 古い写しを消すまでの時間
const COPY_KEEP: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq)]
pub enum Fail {
    /// 共有DBを読めなかった(画面に理由を出す)
    Shared(String),
    /// 思わぬ失敗(Python では例外のまま上がる)
    Crash(String),
}
pub type Read<T> = Result<T, Fail>;

type Stamp = (u64, SystemTime);
#[derive(Clone)]
struct Copied {
    stamp: Stamp,
    path: PathBuf,
    /// 「写し直せ」の世代。違えば、この写しは使わない
    generation: i64,
}
/// 共有DBごとの、いちばん新しい写し。写すのは同時に1つだけ
type Slot = Arc<Mutex<Option<Copied>>>;
static COPIES: LazyLock<Mutex<HashMap<PathBuf, Slot>>> = LazyLock::new(Mutex::default);

pub struct SharedDb {
    pub path: String,
    /// 写しの置き場
    pub cache: PathBuf,
    pub busy: Duration,
    pub generation: i64,
}

pub fn ident(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// 無いと確かめられたか(親フォルダには届いていて、ファイルだけが無い)
pub fn confirmed_missing(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|e| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory))
        && path.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).is_some_and(|p| p.is_dir())
}

/// あるファイルだけを開く(無ければ作らない)
fn connect_existing(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

fn is_usable(path: &Path) -> bool {
    connect_existing(path).and_then(|c| c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))).is_ok()
}

fn remove_copy(path: &Path) {
    for extra in ["", SIDECARS[0], SIDECARS[1], SIDECARS[2]] {
        let _ = std::fs::remove_file(with_suffix(path, extra)); // 開かれていれば、次の機会に消す
    }
}

/// 同じ共有DBの古い写しを片付ける
fn sweep(dir: &Path, stem: &str, ext: &str, keep: &Path) {
    for old in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        let name = file_name(&old);
        let aged = || std::fs::metadata(&old).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d > COPY_KEEP));
        if old != keep && name.starts_with(stem) && name.ends_with(ext) && aged() {
            remove_copy(&old);
        }
    }
}

impl SharedDb {
    /// 見えるか。偽は「無い」ではない(確かめられないときも偽)
    pub fn exists(&self) -> bool {
        Path::new(&self.path).is_file()
    }
    pub fn confirmed_missing(&self) -> bool {
        confirmed_missing(Path::new(&self.path))
    }

    fn require_exists(&self) -> Read<()> {
        let source = Path::new(&self.path);
        match std::fs::metadata(source) {
            Ok(m) if m.is_file() => Ok(()),
            Err(e) if !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Err(Fail::Shared(format!(
                "共有DBを確かめられませんでした ({}): {}\n  共有フォルダに届かない・ほかの処理が掴んでいる・権限が無い、などです。少しして自動でやり直します。",
                self.path, pyos::error_text(&e, source)))),
            _ => Err(Fail::Shared(format!(
                "共有DBが見つかりません: {}\n  ・共有フォルダに届いているか\n  ・設定画面の接続先が正しいか\n  を確認してください。", self.path))),
        }
    }

    /// 手元へ写した場所。大きさと更新時刻と世代が同じなら、前の写しを使う
    pub fn local_copy(&self) -> Read<PathBuf> {
        self.require_exists()?;
        let source = Path::new(&self.path);
        let cannot = |e: &io::Error| Fail::Shared(format!("共有DBを手元へ写せませんでした ({}): {}", self.path, pyos::error_text(e, source)));
        let stamp: Stamp = std::fs::metadata(source).and_then(|m| Ok((m.len(), m.modified()?))).map_err(|e| cannot(&e))?;
        let digest: String = Sha1::digest(self.path.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect();
        let (stem, ext) = (format!("exe_shared_{digest}"), source.extension().map_or_else(|| ".sqlite3".into(), |e| format!(".{}", e.to_string_lossy())));
        let slot = COPIES.lock().unwrap_or_else(|e| e.into_inner()).entry(self.cache.join(&stem)).or_default().clone();
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref().filter(|c| c.stamp == stamp && c.generation == self.generation && c.path.exists()) {
            return Ok(c.path.clone());
        }
        std::fs::create_dir_all(&self.cache).map_err(|e| Fail::Crash(pyos::error_text(&e, &self.cache)))?;
        let target = self.cache.join(format!("{stem}_{}{ext}", pyos::unique()));
        let mut why = "";
        for attempt in 0..2 {
            if let Err(e) = do_copy(source, &target) {
                remove_copy(&target);
                return Err(cannot(&e));
            }
            // 0 バイトの写しは「読めなかった」(sqlite は「表の無いDB」として開けてしまう)
            let empty = std::fs::metadata(&target).is_ok_and(|m| m.len() == 0);
            if !empty && is_usable(&target) {
                *slot = Some(Copied { stamp, path: target.clone(), generation: self.generation });
                sweep(&self.cache, &stem, &ext, &target);
                return Ok(target);
            }
            remove_copy(&target);
            why = if empty { "写しが 0 バイト(空)でした" } else { "写しを sqlite3 として開けませんでした" };
            if attempt == 0 {
                log::warn(NAME, &format!("共有DBの写しが不完全でした。写し直します: {}", self.path));
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Err(Fail::Shared(format!(
            "共有DBを手元へ写せましたが読めませんでした ({}): {why}\n  他の端末が書き込み中の可能性があります。少し待ってからやり直してください。", self.path)))
    }

    fn open(&self) -> Read<Connection> {
        let copy = self.local_copy()?;
        let open = || {
            let conn = connect_existing(&copy)?;
            conn.busy_timeout(self.busy)?;
            conn.pragma_update(None, "query_only", 1)?;
            Ok(conn)
        };
        open().map_err(|e: rusqlite::Error| Fail::Crash(error_text(&e)))
    }

    pub fn table_names(&self) -> Read<Vec<String>> {
        let rows = select_text(&self.open()?, TABLES, &[]).map_err(Fail::Crash)?;
        Ok(rows.iter().map(|r| r.get("name").py_str()).collect())
    }

    /// 1つの表を丸ごと
    pub fn read_table(&self, table: &str) -> Read<Vec<Row>> {
        let conn = self.open()?;
        let sql = format!("SELECT * FROM {}", ident(table));
        conn.prepare(&sql).map(|_| ()).map_err(|e| Fail::Shared(format!("{table} を読めませんでした: {}", error_text(&e))))?;
        select_text(&conn, &sql, &[]).map_err(Fail::Crash)
    }

    /// 読むだけの問い合わせ
    pub fn select(&self, sql: &str, params: &[Value]) -> Read<Vec<Row>> {
        select_text(&self.open()?, sql, params).map_err(|e| Fail::Shared(format!("共有DBを読めませんでした: {e}")))
    }
}
