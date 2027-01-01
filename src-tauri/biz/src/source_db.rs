//! 共有の sqlite3 は、手元へ写してから読む(土2。元: `tools/nippou/nippou/source_db.py`)。
//!
//! - 本体と `-wal`・`-shm`・`-journal` を一緒に写し、`quick_check` を通ったものだけを使う。だめなら3回まで写し直す
//! - 本体の大きさと更新時刻が前と同じなら、前の写しを使う
//! - 写しの名前は Python と同じ(両方が同じ置き場所を使っても、別名で書いてから置き換えるので混ざらない)
//! - 直す(マスタ管理)ときだけ、共有のファイルを開く(`SourceConnection`)
//!
//! カレンダーの読み方は決まりが違う(まず共有を直に開く)ので、`calendar_source_db` に分けてある

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use sha1::{Digest, Sha1};

use crate::connection::open_rw;
use crate::log;
use crate::pynum::Value;
use crate::pyos::{self, abspath, file_name, with_suffix};
use crate::sqlite_toolkit::{error_text, run, select_text, Row};

const NAME: &str = "nippou.source_db";
pub const SUFFIXES: [&str; 2] = [".sqlite3", ".db"];
pub const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
pub const COPY_RETRY: u32 = 3;
pub const COPY_RETRY_WAIT: Duration = Duration::from_millis(400);
pub const SWAP_RETRY: u32 = 30;
pub const SWAP_RETRY_WAIT: Duration = Duration::from_millis(100);
/// 消えかけの付属のファイルを見直す回数と間
const SIDE_RETRY: u32 = 20;
const SIDE_RETRY_WAIT: Duration = Duration::from_millis(25);
const MAGIC: &[u8; 16] = b"SQLite format 3\0";
pub(crate) const TABLES: &str = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

/// 取り込み元を読めなかった理由
pub type Source<T> = Result<T, String>;

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn has_magic(path: &Path) -> io::Result<bool> {
    let mut head = Vec::new();
    std::fs::File::open(path)?.take(16).read_to_end(&mut head)?;
    Ok(head == MAGIC)
}

pub fn looks_like_sqlite(path: &Path) -> bool {
    has_magic(path).unwrap_or(false)
}

/// 写しの名前。元の道から決まる
pub fn copy_name(resolved: &Path) -> String {
    let digest = Sha1::digest(resolved.to_string_lossy().as_bytes());
    let short: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    let part = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
    let ext = part(resolved.extension()).map_or_else(String::new, |e| format!(".{e}"));
    format!("{}_{short}{ext}", part(resolved.file_stem()).unwrap_or_default())
}

/// 中身だけを写す(読み取り専用などの属性は写さない)
fn copy_bytes(src: &Path, dest: &Path) -> io::Result<()> {
    io::copy(&mut std::fs::File::open(src)?, &mut std::fs::File::create(dest)?).map(|_| ())
}

pub(crate) fn do_copy(src: &Path, target: &Path) -> io::Result<()> {
    for extra in SIDECARS {
        let (side, beside) = (with_suffix(src, extra), with_suffix(target, extra));
        pyos::unlink(&beside)?;
        if side.exists() {
            copy_side(&side, &beside)?;
        }
    }
    copy_bytes(src, target)
}

/// 付属のファイルを写す。**写す前に消えたら、書き終わったということ**なので、写さずに進む。
/// Windows では、消えかけのあいだ「断られた」になるので、少し待って見直す
pub(crate) fn copy_side(side: &Path, beside: &Path) -> io::Result<()> {
    let mut left = SIDE_RETRY;
    let mut from = loop {
        match std::fs::File::open(side) {
            Ok(file) => break file,
            Err(e) if pyos::is_missing(&e) => return Ok(()),
            Err(e) if pyos::is_held(&e) && left > 0 => left -= 1,
            Err(e) => return Err(e),
        }
        std::thread::sleep(SIDE_RETRY_WAIT);
    };
    io::copy(&mut from, &mut std::fs::File::create(beside)?).map(|_| ())
}

fn is_intact(path: &Path) -> bool {
    let look = || -> rusqlite::Result<String> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
    };
    look().is_ok_and(|s| s.eq_ignore_ascii_case("ok"))
}

fn swap_in(part: &Path, target: &Path, name: &str) -> Source<()> {
    let go = || -> io::Result<()> {
        for extra in SIDECARS {
            let (side, beside) = (with_suffix(part, extra), with_suffix(target, extra));
            if side.exists() {
                std::fs::rename(side, beside)?;
            } else {
                pyos::unlink(&beside)?;
            }
        }
        std::fs::rename(part, target)
    };
    for attempt in 1..=SWAP_RETRY {
        match go() {
            Ok(()) => return Ok(()),
            Err(e) if pyos::is_held(&e) => {
                if attempt < SWAP_RETRY {
                    std::thread::sleep(SWAP_RETRY_WAIT);
                }
            }
            Err(e) => return Err(format!("{name} の写しを置き換えられません: {}", pyos::error_text(&e, target))),
        }
    }
    Err(format!("{name} の写しを置き換えられません(ほかの読み込みが使っています)。少し待ってからもう一度お試しください。"))
}

type Stamp = (u64, SystemTime);

/// 写す人。写しの置き場所(`<手元>/cache/source`)ごとに1つ
pub struct Copier {
    dir: PathBuf,
    known: Mutex<HashMap<PathBuf, (Stamp, PathBuf)>>,
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// 写し直すまで待つ長さ(試験で縮める)
    pub wait: Duration,
}

fn hold<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Copier {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.into(), known: Mutex::default(), locks: Mutex::default(), wait: COPY_RETRY_WAIT }
    }

    fn remembered(&self, key: &Path, stamp: &Stamp) -> Option<PathBuf> {
        hold(&self.known).get(key).filter(|(s, p)| s == stamp && p.exists()).map(|(_, p)| p.clone())
    }

    /// 手元へ写した場所。写せなければ理由
    pub fn local_copy(&self, path: &Path) -> Source<PathBuf> {
        let (src, name) = (abspath(path), file_name(path));
        let stamp: Stamp = match std::fs::metadata(&src).and_then(|m| Ok((m.len(), m.modified()?))) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(format!("ファイルが見つかりません: {}", path.display())),
            Err(e) => return Err(format!("{name} を確かめられません: {}", pyos::error_text(&e, &src))),
        };
        if let Some(p) = self.remembered(&src, &stamp) {
            return Ok(p);
        }
        let lock = hold(&self.locks).entry(src.clone()).or_default().clone();
        let _one = hold(&lock);
        if let Some(p) = self.remembered(&src, &stamp) {
            return Ok(p);
        }
        if !looks_like_sqlite(path) {
            return Err(format!("sqlite3 のファイルではありません: {name}"));
        }
        pyos::make_dirs(&self.dir)?;
        let target = self.dir.join(copy_name(&src));
        // Python は「.名前.番号.part」。同じ PC の Python と重ならない名前にする
        let part = self.dir.join(format!(".{}.{}.part", file_name(&target), pyos::unique()));
        let done = self.fetch(&src, &part, &target, &name);
        for extra in ["", SIDECARS[0], SIDECARS[1], SIDECARS[2]] {
            let _ = std::fs::remove_file(with_suffix(&part, extra));
        }
        done?;
        hold(&self.known).insert(src, (stamp, target.clone()));
        Ok(target)
    }

    fn fetch(&self, src: &Path, part: &Path, target: &Path, name: &str) -> Source<()> {
        for attempt in 1..=COPY_RETRY {
            do_copy(src, part).map_err(|e| format!("{name} を手元に写せません: {}", pyos::open_text(&e, src)))?;
            if is_intact(part) {
                if attempt > 1 {
                    log::info(NAME, &format!("{name} は {attempt}回目の写しで揃いました"));
                }
                return swap_in(part, target, name);
            }
            log::warn(NAME, &format!("{name} の写しが揃っていません({attempt}回目)。写し直します"));
            std::thread::sleep(self.wait);
        }
        Err(format!("{name} を読める形で写せませんでした(写しが途中で切れています)。書き込みが終わってからもう一度お試しください。"))
    }

    /// 覚えた写しを忘れる(書き戻したあと)。None なら全部
    pub fn forget(&self, path: Option<&Path>) {
        match path {
            Some(p) => {
                hold(&self.known).remove(&abspath(p));
            }
            None => hold(&self.known).clear(),
        }
    }

    /// 写しを読むだけで開く
    pub(crate) fn open(&self, path: &Path) -> Source<Connection> {
        let copy = self.local_copy(path)?;
        let open = || -> rusqlite::Result<Connection> {
            let conn = Connection::open(copy)?;
            conn.busy_timeout(BUSY_TIMEOUT)?;
            conn.pragma_update(None, "query_only", 1)?;
            Ok(conn)
        };
        open().map_err(|e| format!("{} を読めません: {}", file_name(path), error_text(&e)))
    }

    /// 表の一覧。**読めなければ理由**(空は「表が無い」と確かめたときだけ)
    pub fn list_tables(&self, path: &Path) -> Source<Vec<String>> {
        names(&self.open(path)?, TABLES).map_err(|e| format!("{} を読めません: {e}", file_name(path)))
    }

    /// 列の一覧。表が無ければ空
    pub fn columns(&self, path: &Path, table: &str) -> Source<Vec<String>> {
        names(&self.open(path)?, &format!("PRAGMA table_info({})", quote_identifier(table)))
            .map_err(|e| format!("{} を読めません: {e}", file_name(path)))
    }

    pub fn read_table(&self, path: &Path, table: &str) -> Source<Vec<Row>> {
        let sql = format!("SELECT * FROM {}", quote_identifier(table));
        select_text(&self.open(path)?, &sql, &[]).map_err(|e| format!("{} の {table} を読めませんでした: {e}", file_name(path)))
    }

    pub fn read_query(&self, path: &Path, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        select_text(&self.open(path)?, sql, params).map_err(|e| format!("{} を読めませんでした: {e}", file_name(path)))
    }

    /// 表ごとの行数。数えられない表は -1。開けなければ理由
    pub fn table_counts(&self, path: &Path) -> Source<Vec<(String, i64)>> {
        let conn = self.open(path)?;
        let tables = names(&conn, TABLES).map_err(|e| format!("{} を読めません: {e}", file_name(path)))?;
        let count = |t: &str| conn.query_row(&format!("SELECT COUNT(*) FROM {}", quote_identifier(t)), [], |r| r.get(0)).unwrap_or(-1);
        Ok(tables.into_iter().map(|t| { let n = count(&t); (t, n) }).collect())
    }

    /// 開いてみて分かったこと(画面に「なぜ開けないか」を出す)
    pub fn probe(&self, path: &Path) -> Probe {
        let mut out = Probe { path: path.display().to_string(), ..Default::default() };
        match std::fs::metadata(path) {
            Ok(m) => (out.exists, out.size) = (true, m.len()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => out.error = "ファイルがありません".into(),
            Err(e) => out.error = pyos::error_text(&e, path),
        }
        if !out.exists {
            return out;
        }
        out.is_sqlite = looks_like_sqlite(path);
        out.sidecars = SIDECARS.iter().filter(|e| with_suffix(path, e).exists()).map(|e| e.trim_start_matches('-').into()).collect();
        let mut look = || -> Source<()> {
            let copy = self.local_copy(path)?;
            out.copied_to = copy.display().to_string();
            out.copied_at = std::fs::metadata(&copy).and_then(|m| m.modified()).map(|at| chrono::DateTime::<chrono::Local>::from(at).format("%Y/%m/%d %H:%M:%S").to_string()).unwrap_or_default();
            let conn = self.open(path)?;
            let fail = |e: String| format!("{} を読めません: {e}", file_name(path));
            out.journal = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(|e| fail(error_text(&e)))?;
            out.tables = names(&conn, TABLES).map_err(fail)?;
            Ok(())
        };
        if let Err(e) = look() {
            out.error = e;
        }
        out
    }
}

pub(crate) fn names(conn: &Connection, sql: &str) -> Source<Vec<String>> {
    Ok(select_text(conn, sql, &[])?.iter().map(|r| r.get("name").py_str()).collect())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub path: String,
    pub exists: bool,
    pub size: u64,
    pub is_sqlite: bool,
    pub sidecars: Vec<String>,
    pub copied_to: String,
    /// 写した元のファイルの日時(`年/月/日 時:分:秒`)
    pub copied_at: String,
    pub journal: String,
    pub tables: Vec<String>,
    pub error: String,
}

impl Probe {
    pub fn ok(&self) -> bool {
        !self.copied_to.is_empty() && self.error.is_empty()
    }
}

/// 名前の候補を順に探す。拡張子は `.sqlite3` → `.db`
pub fn find(directory: &Path, names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let stem = Path::new(name).file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        for suffix in SUFFIXES {
            let candidate = directory.join(format!("{stem}{suffix}"));
            match candidate.try_exists() {
                Ok(true) => return Some(candidate),
                Ok(false) => {}
                Err(_) => return None,
            }
        }
    }
    None
}

/// 変換の途中で残ったファイル
pub fn is_leftover(path: &Path) -> bool {
    file_name(path).contains(".pending_")
}

pub fn list_source_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path())
        .filter(|p| SUFFIXES.iter().any(|s| {
            let name = file_name(p);
            // Windows の `glob` は大文字小文字を区別しない
            if cfg!(windows) { name.to_lowercase().ends_with(s) } else { name.ends_with(s) }
        }) && !is_leftover(p))
        .collect();
    found.sort();
    found
}

/// 共有のファイルを直すための接続(マスタ管理)。閉じるときに写しを忘れさせるのは呼ぶ側
pub struct SourceConnection {
    conn: Connection,
}

/// 列と値
pub type Pairs<'a> = &'a [(&'a str, Value)];

impl SourceConnection {
    pub fn open(path: &Path, foreign_keys: bool) -> Source<Self> {
        let open = || -> Result<Connection, String> {
            let conn = open_rw(path, false, None, BUSY_TIMEOUT).map_err(|e| e.to_string())?;
            if foreign_keys {
                conn.pragma_update(None, "foreign_keys", 1).map_err(|e| error_text(&e))?;
            }
            Ok(conn)
        };
        Ok(Self { conn: open().map_err(|e| format!("{} を開けません: {e}", file_name(path)))? })
    }

    pub fn query(&self, sql: &str, params: &[Value]) -> Source<Vec<Row>> {
        select_text(&self.conn, sql, params)
    }

    pub fn table_names(&self) -> Source<Vec<String>> {
        names(&self.conn, TABLES)
    }

    /// 1文を書いて、影響した行の数を返す
    pub fn execute(&self, sql: &str, params: &[Value]) -> Source<i64> {
        run(&self.conn, sql, params).map_err(|e| error_text(&e))
    }

    pub fn insert(&self, table: &str, values: Pairs) -> Source<i64> {
        if values.is_empty() {
            return Err("入れる値がありません。".into());
        }
        let cols: Vec<String> = values.iter().map(|(k, _)| quote_identifier(k)).collect();
        let sql = format!("INSERT INTO {} ({}) VALUES ({})", quote_identifier(table), cols.join(", "), vec!["?"; values.len()].join(", "));
        self.execute(&sql, &params(&[values]))
    }

    pub fn update(&self, table: &str, values: Pairs, target: Pairs) -> Source<i64> {
        if values.is_empty() {
            return Err("書き換える値がありません。".into());
        }
        let conds = conditions(target)?;
        let sets: Vec<String> = values.iter().map(|(k, _)| format!("{} = ?", quote_identifier(k))).collect();
        self.execute(&format!("UPDATE {} SET {} WHERE {conds}", quote_identifier(table), sets.join(", ")), &params(&[values, target]))
    }

    pub fn delete(&self, table: &str, target: Pairs) -> Source<i64> {
        self.execute(&format!("DELETE FROM {} WHERE {}", quote_identifier(table), conditions(target)?), &params(&[target]))
    }

    /// 何文かを1つにまとめて書く。途中で断られたら、全部なかったことにする
    pub fn transaction<T>(&self, work: impl FnOnce(&Self) -> Source<T>) -> Source<T> {
        self.execute("BEGIN IMMEDIATE", &[])?;
        let done = work(self).and_then(|v| self.execute("COMMIT", &[]).map(|_| v));
        if done.is_err() {
            let _ = self.execute("ROLLBACK", &[]);
        }
        done
    }
}

fn conditions(target: Pairs) -> Source<String> {
    if target.is_empty() {
        return Err("どの行かが決まっていません。".into());
    }
    Ok(target.iter().map(|(k, _)| format!("{} = ?", quote_identifier(k))).collect::<Vec<_>>().join(" AND "))
}

fn params(parts: &[Pairs]) -> Vec<Value> {
    parts.iter().flat_map(|p| p.iter().map(|(_, v)| v.clone())).collect()
}
