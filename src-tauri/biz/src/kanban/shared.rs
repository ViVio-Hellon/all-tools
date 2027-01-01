//! 共有DB(看板マスタ・看板履歴)の読み方と書き方(元: `kanban/db/shared.py`)。
//!
//! 読むときは共有のファイルを直接開かず、手元へ写してから読む。写しは上書きせず、写すたびに新しい名前で作る。
//! 名前の頭は Python と変える(古い写しの片付けで、相手がいま使っている写しを消さないため)

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags};
use sha1::{Digest, Sha1};

use super::lines::is_kanban_table;
use crate::log;
use crate::pynum::Value;
use crate::pyos::{self, file_name, with_suffix};
use crate::source_db::{do_copy, SIDECARS, TABLES};
use crate::sqlite_toolkit::{error_text, is_lock_error, run, select_text, Row};

const NAME: &str = "kanban";
/// ロックに当たったときに待つ秒数
const WAITS: [u64; 3] = [1, 2, 3];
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
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Self::Shared(t) | Self::Crash(t)) = self;
        f.write_str(t)
    }
}

/// 共有DB を読めなかったときだけ、画面に理由を出す(思わぬ失敗は、そのまま上げる)
pub trait Soft<T> {
    fn soft(self) -> Result<Result<T, String>, String>;
}
impl<T> Soft<T> for Read<T> {
    fn soft(self) -> Result<Result<T, String>, String> {
        match self {
            Ok(v) => Ok(Ok(v)),
            Err(Fail::Shared(why)) => Ok(Err(why)),
            Err(Fail::Crash(why)) => Err(why),
        }
    }
}

/// 行を1つだけ指す番号(SQLite の rowid)を、行に添えるときの名前
pub const ROW_KEY: &str = "__行";

/// 書く1文と値
pub type Statement = (String, Vec<Value>);
/// 1文の結果
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub ok: bool,
    pub affected: i64,
    pub error: String,
}
impl Outcome {
    /// 行に当たった
    pub fn hit(&self) -> bool {
        self.ok && self.affected > 0
    }
    /// 通ったが、当たる行が無かった
    pub fn missed(&self) -> bool {
        self.ok && self.affected == 0
    }
}
/// 表1つ。列は、名前と型の種類(NUMBER / DATE / TEXT)
pub struct Snapshot {
    pub columns: Vec<(String, &'static str)>,
    pub rows: Vec<Row>,
}

type Stamp = (u64, SystemTime);
#[derive(Clone)]
struct Copied {
    stamp: Stamp,
    path: PathBuf,
    /// 「写し直せ」の世代。違えば、この写しは使わない
    generation: u64,
}
/// 共有DBごとの、いちばん新しい写し。写すのは同時に1つだけ
type Slot = Arc<Mutex<Option<Copied>>>;
static COPIES: LazyLock<Mutex<HashMap<PathBuf, Slot>>> = LazyLock::new(Mutex::default);
/// 共有DB ごとの「写し直せ」の世代と、Python から聞いた世代
static GENERATIONS: LazyLock<Mutex<HashMap<String, (u64, i64)>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn generation<T>(path: &str, look: impl FnOnce(&mut (u64, i64)) -> T) -> T {
    let mut all = GENERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    look(all.entry(path.into()).or_default())
}
/// Python の側で「写し直せ」と言われていれば、こちらも写し直す
pub fn follow_generation(path: &str, python: i64) {
    generation(path, |g| if g.1 != python {
        *g = (NEXT.fetch_add(1, Ordering::SeqCst), python);
    });
}

#[derive(Clone)]
pub struct SharedDb {
    pub path: String,
    /// 写しの置き場
    pub cache: PathBuf,
    pub busy: Duration,
    pub max_retry: u32,
    /// 手元へ写した回数(設定画面に出る)
    pub copies: Arc<AtomicU64>,
}

pub fn ident(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// 無いと確かめられたか(親フォルダには届いていて、ファイルだけが無い)
pub fn confirmed_missing(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|e| pyos::is_missing(&e))
        && path.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).is_some_and(|p| p.is_dir())
}

/// あるファイルだけを開く(無ければ作らない)
pub fn connect_existing(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub fn is_usable(path: &Path) -> bool {
    connect_existing(path).and_then(|c| c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))).is_ok()
}

/// そのファイルの (看板の表, ほかの表)。看板マスタかを見分ける
pub fn kanban_tables_in(path: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let conn = connect_existing(path).map_err(|e| error_text(&e))?;
    let rows = select_text(&conn, TABLES, &[])?;
    Ok(rows.iter().map(|r| r.get("name").py_str()).partition(|n| is_kanban_table(n)))
}

/// 看板の表が無いファイルを断る文
pub fn not_kanban_reason(path: &str, others: &[String]) -> String {
    let shown = others[..others.len().min(5)].join("、") + if others.len() > 5 { " …" } else { "" };
    let inside = if shown.is_empty() { "(表が 1 つもありません)".into() } else { format!("(入っている表: {shown})") };
    format!("看板の表(看板_LVC など)が 1 つもありません: {path}\n梱包資材マスタなど、別のツールのファイルではありませんか。{inside}")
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
            Err(e) if !pyos::is_missing(&e) => Err(Fail::Shared(format!(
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
        // 世代は写す前に読む(写している最中に言われたら、次に読むときに写し直す)
        let turn = generation(&self.path, |g| g.0);
        let slot = COPIES.lock().unwrap_or_else(|e| e.into_inner()).entry(self.cache.join(&stem)).or_default().clone();
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref().filter(|c| c.stamp == stamp && c.generation == turn && c.path.exists()) {
            return Ok(c.path.clone());
        }
        pyos::make_dirs(&self.cache).map_err(Fail::Crash)?;
        let target = self.cache.join(format!("{stem}_{}{ext}", pyos::unique()));
        let mut why = "";
        for attempt in 0..2 {
            if let Err(e) = do_copy(source, &target) {
                remove_copy(&target);
                // ほかの端末が書いている一瞬は、Windows では写すことも断られる。1度だけ待って写し直す
                if attempt == 0 && pyos::is_held(&e) {
                    log::warn(NAME, &format!("共有DBが使用中で写せませんでした。写し直します: {}", self.path));
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                return Err(cannot(&e));
            }
            // 0 バイトの写しは「読めなかった」(sqlite は「表の無いDB」として開けてしまう)
            let empty = std::fs::metadata(&target).is_ok_and(|m| m.len() == 0);
            if !empty && is_usable(&target) {
                self.copies.fetch_add(1, Ordering::Relaxed);
                log::debug(NAME, &format!("共有DBを手元へ写しました: {} → {}", self.path, target.display()));
                *slot = Some(Copied { stamp, path: target.clone(), generation: turn });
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

    pub fn column_names(&self, table: &str) -> Read<Vec<String>> {
        let rows = select_text(&self.open()?, &format!("PRAGMA table_info({})", ident(table)), &[]).map_err(|e| Fail::Shared(format!("{table} の列を読めませんでした: {e}")))?;
        Ok(rows.iter().map(|r| r.get("name").py_str()).collect())
    }

    /// 1つの表を、列の型と一緒に
    pub fn snapshot(&self, table: &str) -> Read<Snapshot> {
        self.snapshot_with(table, "")
    }
    /// 行に `ROW_KEY` を添えて読む。rowid の無い表は、添えずに読む
    pub fn snapshot_keyed(&self, table: &str) -> Read<Snapshot> {
        self.snapshot_with(table, &format!("rowid AS {}, ", ident(ROW_KEY))).or_else(|e| if matches!(e, Fail::Shared(_)) { self.snapshot(table) } else { Err(e) })
    }
    fn snapshot_with(&self, table: &str, extra: &str) -> Read<Snapshot> {
        let conn = self.open()?;
        let sql = format!("SELECT {extra}* FROM {}", ident(table));
        let names: Vec<String> = conn.prepare(&sql).map(|s| s.column_names().iter().filter(|n| **n != ROW_KEY).map(|n| n.to_string()).collect())
            .map_err(|e| Fail::Shared(format!("{table} を読めませんでした: {}", error_text(&e))))?;
        let info = select_text(&conn, &format!("PRAGMA table_info({})", ident(table)), &[]).unwrap_or_default();
        let kind = |name: &str| {
            let declared = info.iter().find(|r| r.get("name").py_str() == name).map_or_else(String::new, |r| r.get("type").text_or_empty().to_uppercase());
            let has = |words: &[&str]| words.iter().any(|w| declared.contains(w));
            if has(&["DATE", "TIME"]) { "DATE" } else if has(&["INT", "REAL", "NUM", "DOUB", "FLOA", "DEC"]) { "NUMBER" } else { "TEXT" }
        };
        let rows = select_text(&conn, &sql, &[]).map_err(Fail::Crash)?;
        Ok(Snapshot { columns: names.into_iter().map(|n| { let k = kind(&n); (n, k) }).collect(), rows })
    }

    // ---------------------------------------------------------------- 書く
    /// 次に読むときは、必ず写し直す(共有フォルダは、書いた直後に前の大きさ・時刻を返すことがある)
    pub fn forget(&self) {
        generation(&self.path, |g| g.0 = NEXT.fetch_add(1, Ordering::SeqCst));
    }

    fn open_to_write(&self) -> Read<Connection> {
        self.require_exists()?;
        // WAL にはしない(共有フォルダの上では開けなくなる)
        connect_existing(Path::new(&self.path)).and_then(|c| c.busy_timeout(self.busy).map(|()| c))
            .map_err(|e| Fail::Shared(format!("共有DBを開けませんでした ({}): {}", self.path, error_text(&e))))
    }

    /// 1文ずつ確定する。ロックが解けなければ、残りは送らずに「ロック中」と返す
    pub fn execute(&self, statements: &[Statement]) -> Read<Vec<Outcome>> {
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.open_to_write()?;
        let mut out: Vec<Outcome> = Vec::new();
        for (sql, params) in statements {
            out.push(self.one(&conn, sql, params));
            let last = &out[out.len() - 1];
            if !last.ok && is_lock_error(&last.error) {
                let (locked, left) = (last.clone(), statements.len() - out.len());
                if left > 0 {
                    log::warn(NAME, &format!("共有DBがロックされたままなので、残りの {left} 文は次の回に送ります: {}", self.path));
                }
                out.resize(statements.len(), locked);
                break;
            }
        }
        drop(conn);
        if out.iter().any(|o| o.ok) {
            self.forget();
        }
        Ok(out)
    }

    fn one(&self, conn: &Connection, sql: &str, params: &[Value]) -> Outcome {
        let mut attempt = 0;
        loop {
            let error = match run(conn, sql, params) {
                Ok(affected) => return Outcome { ok: true, affected, error: String::new() },
                Err(e) => error_text(&e),
            };
            if !is_lock_error(&error) || attempt >= self.max_retry {
                log::error(NAME, &format!("共有DB: 実行に失敗 {error} / SQL={sql}"));
                return Outcome { error, ..Outcome::default() };
            }
            let wait = WAITS[(attempt as usize).min(WAITS.len() - 1)];
            attempt += 1;
            log::warn(NAME, &format!("共有DB: ロック競合({attempt} 回目)。{wait} 秒待ちます"));
            std::thread::sleep(Duration::from_secs(wait));
        }
    }

    /// まとめて1回で確定する。断られたら、書く前に戻す
    pub fn transaction<T>(&self, work: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        let mut conn = self.open_to_write().map_err(|e| e.to_string())?;
        let done = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| error_text(&e))?;
            let out = work(&tx)?;
            tx.commit().map_err(|e| error_text(&e))?;
            Ok(out)
        })();
        self.forget();
        done
    }

    /// 表まで作る。`fresh` でなければ、あるファイルだけを開く。前から表があったら真
    pub fn create(&self, fresh: bool, table: &str, statements: &[&str]) -> Result<bool, String> {
        let flags = if fresh { OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE } else { OpenFlags::SQLITE_OPEN_READ_WRITE };
        let work = || -> rusqlite::Result<bool> {
            let conn = Connection::open_with_flags(&self.path, flags)?;
            conn.busy_timeout(Duration::from_secs(5))?;
            let had = conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")?.exists([table])?;
            statements.iter().try_for_each(|sql| conn.execute_batch(sql))?;
            Ok(had)
        };
        let had = work().map_err(|e| error_text(&e))?;
        self.forget();
        Ok(had)
    }

    /// 別のファイルを `src` としてつないで、1文を動かす。書いた行数
    pub fn with_attached(&self, other: &Path, sql: &str) -> Result<usize, String> {
        let work = || -> rusqlite::Result<usize> {
            let conn = connect_existing(Path::new(&self.path))?;
            conn.busy_timeout(self.busy)?;
            conn.execute("ATTACH DATABASE ? AS src", [other.to_string_lossy()])?;
            conn.execute(sql, [])
        };
        work().map_err(|e| error_text(&e))
    }
}
