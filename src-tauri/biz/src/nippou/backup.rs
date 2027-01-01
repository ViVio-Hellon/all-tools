//! 控え(LocalBackup)と手元DB をそろえる(元: `services/local_backup.py`)
//!
//! - 手元 → 控え: 保存・送れた印・消した のたびに入る「待ち」(`backup_pending`)を、ラインごとに1つの取引で写す
//! - 控え → 手元: 同じラインのほかの PC が保存した、手元より新しいページだけ。**中身が同じなら触らない**
//! - いま打っているページは、控えのほうが新しくても手元へ戻さない
//! - 置き場所に届くか・やり直しの間合い・打っているページは、日報(Python)が知っていて渡す

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDateTime;
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value as J};

use super::hand::{drop_page, key_params, queue_all, unqueue, written, THE_PAGE};
use super::push::{page_keys, Write};
use super::store::{page_text, tuple, columns, ensure_schema, raw, why, Done, Key, PageKey, Store};
use super::summary::first_file;
use super::text;
use crate::connection::{connect_readonly, file_state, open_rw};
use crate::line_names;
use crate::log;
use crate::pynum::Value;
use crate::sqlite_toolkit::error_text;

const NAME: &str = "nippou.services.local_backup";
const BUSY: Duration = Duration::from_secs(10);

type Sql<T> = rusqlite::Result<T>;
/// (保存した時刻, 中身の指紋)
type Stamp = (String, String);

/// したこと
#[derive(Default)]
struct Told {
    written: usize,
    removed: usize,
    pulled: usize,
    adopted: usize,
    error: String,
    /// 手元の中身が変わった直
    shifts: Vec<Key>,
    /// ほかの端末のページを、この端末の中身で置き換えた(ページ・PC・時刻)
    replaced: Vec<J>,
    /// 手元にあったのに、ほかの中身に置き換わった・消えた直
    lost: Vec<Key>,
}

impl Told {
    fn json(mut self, conn: &Connection, first: bool) -> Done<J> {
        self.shifts.sort();
        self.shifts.dedup();
        self.lost.sort();
        self.lost.dedup();
        let pending: i64 = conn.query_row("SELECT COUNT(*) FROM backup_pending", [], |r| r.get(0)).map_err(why)?;
        Ok(json!({"written": self.written, "removed": self.removed, "pulled": self.pulled, "adopted": self.adopted, "pending": pending, "error": self.error, "shifts": self.shifts, "lost": self.lost, "replaced": self.replaced, "first": first}))
    }
}

/// 控えの置き場所。`base` は LocalBackup を作ってよい所(候補)、`files` はラインごとの、その下の道
struct Place<'a> {
    base: PathBuf,
    files: &'a J,
}

impl<'a> Place<'a> {
    fn of(given: &'a J) -> Self {
        let bases: Vec<&Path> = given["base"].as_array().into_iter().flatten().filter_map(J::as_str).map(Path::new).collect();
        Self { base: bases.iter().find(|p| p.is_dir()).or(bases.last()).map(|p| p.to_path_buf()).unwrap_or_default(), files: &given["files"] }
    }
    /// 知らないライン(頼んだあとに入った待ち)なら `None`
    fn file(&self, line: &str) -> Option<PathBuf> {
        Some(self.base.join(self.files[line].as_str()?))
    }
    fn write(&self, path: &Path) -> Done<Connection> {
        let conn = open_rw(path, true, Some(&self.base), BUSY).map_err(|e| e.to_string())?;
        conn.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(why)?;
        conn.pragma_update(None, "foreign_keys", 1).map_err(why)?;
        ensure_schema(&conn).map_err(why)?;
        Ok(conn)
    }
    /// 読むだけで開く。無いと確かめられたら `None`
    fn read(&self, path: &Path) -> Done<Option<Connection>> {
        if !file_state(path).map_err(|e| e.to_string())? {
            return Ok(None);
        }
        connect_readonly(path, BUSY).map(Some).map_err(|e| e.to_string())
    }
}

pub(super) fn stamp(conn: &Connection, key: &PageKey) -> Sql<Option<Stamp>> {
    conn.prepare_cached(&format!("SELECT COALESCE(saved_at, ''), COALESCE(content_hash, '') FROM daily_header WHERE {THE_PAGE}"))?.query_row(params_from_iter(key_params(key)), |r| Ok((r.get(0)?, r.get(1)?))).optional()
}

/// 控えのほうが新しく、中身も違うか
fn newer(theirs: Option<&Stamp>, mine: Option<&Stamp>) -> bool {
    match (theirs, mine) {
        (None, _) => false,
        (_, None) => true,
        (Some(t), Some(m)) => t.0 > m.0 && t.1 != m.1,
    }
}

/// この端末が、最後に控えとそろえた中身の指紋
fn base_of(conn: &Connection, key: &PageKey) -> Sql<String> {
    conn.prepare_cached(&format!("SELECT COALESCE(base_hash, '') FROM daily_header WHERE {THE_PAGE}"))?.query_row(params_from_iter(key_params(key)), |r| r.get(0)).optional().map(Option::unwrap_or_default)
}

fn settle(conn: &Connection, key: &PageKey) -> Sql<()> {
    conn.prepare_cached(&format!("UPDATE daily_header SET base_hash=content_hash WHERE {THE_PAGE}"))?.execute(params_from_iter(key_params(key))).map(|_| ())
}

/// 両方にある列だけを、行ごと写す。写した行の数
fn copy_rows(from: &Connection, to: &Connection, table: &str, how: &str, key: &PageKey) -> Sql<usize> {
    let theirs = columns(to, table)?;
    let cols: Vec<String> = columns(from, table)?.into_iter().filter(|c| theirs.contains(c)).collect();
    if cols.is_empty() {
        return Ok(0);
    }
    let names = cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    let rows: Vec<Vec<Value>> = from.prepare(&format!("SELECT {names} FROM {table} WHERE {THE_PAGE}"))?
        .query_map(params_from_iter(key_params(key)), |r| (0..cols.len()).map(|i| r.get_ref(i).map(raw)).collect())?.collect::<Sql<_>>()?;
    let mut st = to.prepare(&format!("{how} INTO {table} ({names}) VALUES ({})", vec!["?"; cols.len()].join(", ")))?;
    rows.iter().try_for_each(|row| st.execute(params_from_iter(row)).map(|_| ()))?;
    Ok(rows.len())
}

/// 1ページを入れ替える。元に無ければ消えるだけで、false
pub(super) fn copy_page(from: &Connection, to: &Connection, key: &PageKey) -> Sql<bool> {
    drop_page(to, key)?;
    let there = copy_rows(from, to, "daily_header", "INSERT", key)? > 0;
    if there {
        copy_rows(from, to, "daily_detail", "INSERT", key)?;
    }
    Ok(there)
}

/// 「消した記録」も写す。前の版の控えには表が無い。写せなくても、ページの写しは止めない
fn copy_removals(from: &Connection, to: &Connection, key: &PageKey) {
    if let Err(e) = copy_rows(from, to, "page_removal", "INSERT OR REPLACE", key) {
        log::error(NAME, &format!("消した記録を控えへ写せませんでした key={}: {}", page_text(key), error_text(&e)));
    }
}

/// 控えから手元へ、1ページ
fn take(from: &Connection, hand: &Connection, key: &PageKey) -> Done<()> {
    written(hand, |c| copy_page(from, c, key).and_then(|_| settle(c, key)))
}

/// 控えにあるのが、**ほかの端末が保存した、この端末の知らない中身**なら(PC・時刻)
fn stranger(there: &Connection, hand: &Connection, key: &PageKey, mine: &Stamp, pc: &str) -> Sql<Option<(String, String)>> {
    if !columns(there, "daily_header")?.iter().any(|c| c == "saved_pc") {
        return Ok(None);
    }
    let owner: Option<(String, String, String)> = there.prepare_cached(&format!("SELECT COALESCE(saved_pc, ''), COALESCE(saved_at, ''), COALESCE(content_hash, '') FROM daily_header WHERE {THE_PAGE}"))?
        .query_row(params_from_iter(key_params(key)), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((who, at, print)) = owner else { return Ok(None) };
    let unknown = !who.is_empty() && who != pc && !print.is_empty() && print != mine.1 && print != base_of(hand, key)?;
    Ok(unknown.then_some((who, at)))
}

/// `('2026-08-03T08:00:00', '指紋')`。無ければ `None`
fn stamp_text(s: &Option<Stamp>) -> String {
    s.as_ref().map_or_else(|| "None".into(), |s| tuple(&[json!(s.0), json!(s.1)]))
}

fn open_key(given: &J) -> Option<PageKey> {
    page_keys(&json!([given["editing"]])).into_iter().next()
}

/// 待っているページを、控えへ写す
pub fn flush(given: &J, _: NaiveDateTime) -> Result<J, String> {
    let (store, place, editing) = (Store::open(first_file(&given["places"]))?, Place::of(given), open_key(given));
    let hand = store.conn();
    let waiting: Vec<(PageKey, String)> = hand.prepare("SELECT report_date, line, shift, page, queued_at FROM backup_pending ORDER BY queued_at, rowid").map_err(why)?
        .query_map([], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), r.get(4)?))).map_err(why)?.collect::<Sql<_>>().map_err(why)?;
    let mut lines: Vec<&str> = Vec::new();
    for (key, _) in &waiting {
        if !lines.contains(&key.1.as_str()) {
            lines.push(&key.1);
        }
    }
    let mut told = Told::default();
    for line in lines {
        let Some(path) = place.file(line) else { continue };
        let keys: Vec<_> = waiting.iter().filter(|(k, _)| k.1 == line).collect();
        let there = match place.write(&path) {
            Ok(there) => there,
            Err(e) => {
                log::warn(NAME, &format!("控えを開けませんでした {}: {e}", path.display()));
                told.error = format!("{} を開けません: {e}", path.display());
                continue;
            }
        };
        if let Err(e) = flush_line(hand, &there, &keys, editing.as_ref(), text(given, "pc"), &mut told) {
            log::warn(NAME, &format!("控えへ写せませんでした {line}: {e}"));
            told.error = format!("{} の控えへ写せませんでした: {e}", line_names::label(line, ""));
        }
    }
    told.json(hand, false)
}

fn flush_line(hand: &Connection, there: &Connection, keys: &[&(PageKey, String)], editing: Option<&PageKey>, pc: &str, told: &mut Told) -> Done<()> {
    let (mut done, mut copied) = (Vec::new(), Vec::new());
    let mut tx = Write::new(there);
    tx.begin().map_err(why)?;
    for one in keys {
        let key = &one.0;
        let (mine, mut theirs) = (stamp(hand, key).map_err(why)?, stamp(there, key).map_err(why)?);
        // 控えが「最後にそろえた中身」のままで、手元だけが変わったなら、時計が戻っていても手元が新しい
        if let (Some(m), Some(t)) = (&mine, &mut theirs) {
            if base_of(hand, key).map_err(why)? == t.1 && t.1 != m.1 {
                t.0 = t.0.clone().min(m.0.clone());
            }
        }
        let back = mine.is_some() && newer(theirs.as_ref(), mine.as_ref());
        if back && editing == Some(key) {
            log::warn(NAME, &format!("控えのほうが新しいページですが、この画面で打っている最中なので戻しません(離れたあとに揃えます。別のPCの時計がずれていると、古い中身が新しく見えることがあります) key={} 控え={} 手元={}", page_text(key), stamp_text(&theirs), stamp_text(&mine)));
            continue;
        }
        if back {
            take(there, hand, key)?;
            told.pulled += 1;
            told.shifts.push((key.0.clone(), key.1.clone(), key.2.clone()));
        } else {
            if let Some(mine) = &mine {
                if let Ok(Some((who, at))) = stranger(there, hand, key, mine, pc) {
                    log::warn(NAME, &format!("ほかの端末({who}・{at} に保存)の控えのページを、この端末の中身で置き換えます key={}", page_text(key)));
                    told.replaced.push(json!([key, who, at]));
                }
            }
            if copy_page(hand, there, key).map_err(why)? {
                told.written += 1;
                copied.push(key);
            } else if theirs.is_some() {
                told.removed += 1;
                copy_removals(hand, there, key);
            }
        }
        done.push(one);
    }
    tx.commit().map_err(why)?;
    written(hand, |c| {
        copied.iter().try_for_each(|k| settle(c, k))?;
        done.iter().try_for_each(|one| unqueue(c, &one.0, Some(&one.1)))
    })
}

/// 手元・控えの、そのラインのページ
struct Seen {
    at: Stamp,
    /// 共有へ送り済みなら(送った時刻・送った中身)
    sent: Option<Stamp>,
    base: String,
    unsent: bool,
}

fn seen(conn: &Connection, line: &str) -> Sql<Vec<(PageKey, Seen)>> {
    let based = columns(conn, "daily_header")?.iter().any(|c| c == "base_hash");
    let base = if based { "COALESCE(base_hash, '')" } else { "''" };
    conn.prepare(&format!("SELECT report_date, line, shift, page, COALESCE(saved_at, ''), COALESCE(content_hash, ''), dirty, COALESCE(synced_at, ''), COALESCE(synced_hash, ''), {base} FROM daily_header WHERE line=? ORDER BY report_date, rowid"))?
        .query_map([line], |r| {
            let (dirty, sent): (i64, String) = (r.get(6)?, r.get(8)?);
            let sent = if dirty == 0 && !sent.is_empty() { Some((r.get(7)?, sent)) } else { None };
            Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), Seen { at: (r.get(4)?, r.get(5)?), sent, base: r.get(9)?, unsent: dirty == 1 }))
        })?.collect()
}

/// ほかの PC で消したページ → 消したときの中身の指紋
fn removed_there(there: &Connection, line: &str) -> HashMap<PageKey, HashSet<String>> {
    let read = || -> Sql<Vec<(PageKey, String)>> {
        there.prepare("SELECT report_date, line, shift, page, COALESCE(content_hash, '') FROM page_removal WHERE line=?")?.query_map([line], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), r.get(4)?)))?.collect()
    };
    let mut out: HashMap<PageKey, HashSet<String>> = HashMap::new();
    for (key, print) in read().unwrap_or_default() {
        out.entry(key).or_default().insert(print);
    }
    out
}

/// 控えから、手元より新しいページを受け取る。手元にしか無いページは、写す待ちに入れる
pub fn pull(given: &J, now: NaiveDateTime) -> Result<J, String> {
    let (store, place, line) = (Store::open(first_file(&given["places"]))?, Place::of(given), text(given, "line"));
    let (hand, path) = (store.conn(), place.file(line).unwrap_or_default());
    let mut told = Told::default();
    let first = pull_line(hand, &place, &path, line, open_key(given).as_ref(), now, &mut told).unwrap_or_else(|e| {
        log::warn(NAME, &format!("控えを読めませんでした(手元はそのまま。次の回にやり直します) {}: {e}", path.display()));
        told.error = format!("{} を読めませんでした: {e}", path.display());
        told.shifts.clear();
        told.lost.clear();
        false
    });
    told.json(hand, first)
}

fn pull_line(hand: &Connection, place: &Place, path: &Path, line: &str, editing: Option<&PageKey>, now: NaiveDateTime, told: &mut Told) -> Done<bool> {
    let there = place.read(path)?;
    let theirs = there.as_ref().map_or(Ok(Vec::new()), |c| seen(c, line)).map_err(why)?;
    let mine = seen(hand, line).map_err(why)?;
    let (at, known): (HashMap<_, _>, HashMap<_, _>) = (theirs.iter().map(|(k, s)| (k, s)).collect(), mine.iter().map(|(k, s)| (k, s)).collect());
    let waiting: HashSet<PageKey> = hand.prepare("SELECT report_date, line, shift, page FROM backup_pending").map_err(why)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(why)?.collect::<Sql<_>>().map_err(why)?;
    let gone = there.as_ref().map(|c| removed_there(c, line)).unwrap_or_default();
    // 手元は最後にそろえたままで、控えだけが変わった(時計が戻っていても、控えが新しい)
    let moved = |key: &PageKey| matches!((known.get(key), at.get(key)), (Some(m), Some(t)) if !m.base.is_empty() && m.at.1 == m.base && t.at.1 != m.base);
    let shift = |key: &PageKey| (key.0.clone(), key.1.clone(), key.2.clone());
    for (key, t) in &theirs {
        let m = known.get(key);
        if (m.is_none() && waiting.contains(key)) || editing == Some(key) {
            continue;
        }
        let Some(from) = &there else { continue };
        if newer(Some(&t.at), m.map(|m| &m.at)) || moved(key) {
            if m.is_some() {
                told.lost.push(shift(key));
            }
            take(from, hand, key)?;
            told.pulled += 1;
            told.shifts.push(shift(key));
        } else if let (Some(m), Some((when, print))) = (m.filter(|m| m.unsent), &t.sent) {
            if !m.at.1.is_empty() && *print == m.at.1 {
                let mut values = vec![Value::Text(when.clone()), Value::Text(print.clone())];
                values.extend(key_params(key));
                values.push(Value::Text(print.clone()));
                written(hand, |c| c.execute(&format!("UPDATE daily_header SET dirty=0, synced_at=?, synced_hash=? WHERE {THE_PAGE} AND dirty=1 AND content_hash=?"), params_from_iter(&values)))?;
                told.adopted += 1;
            }
        }
    }
    let mut send = Vec::new();
    for (key, m) in &mine {
        let t = at.get(key);
        if t.is_none() && !m.at.1.is_empty() && gone.get(key).is_some_and(|g| g.contains(&m.at.1)) {
            written(hand, |c| {
                drop_page(c, key)?;
                if let Some(from) = &there {
                    copy_removals(from, c, key);
                }
                Ok(())
            })?;
            log::warn(NAME, &format!("ほかの PC で消したページなので、この端末からも消しました key={}", page_text(key)));
            told.removed += 1;
            told.lost.push(shift(key));
        } else if t.is_none_or(|t| newer(Some(&m.at), Some(&t.at)) && !moved(key)) {
            send.push(key.clone());
        }
    }
    queue_all(hand, &send, now)?;
    Ok(mine.is_empty())
}

/// 控えの1直を、手元へ呼び出す(手元より新しいページだけ)
pub fn import(given: &J, _: NaiveDateTime) -> Result<J, String> {
    let (store, place, line) = (Store::open(first_file(&given["places"]))?, Place::of(given), text(given, "line"));
    let (hand, path) = (store.conn(), place.file(line).unwrap_or_default());
    let mut told = Told::default();
    match place.read(&path)? {
        None => told.error = format!("{line} の控えがありません({})", path.display()),
        Some(there) => {
            let (date, shift) = (text(given, "date"), text(given, "shift"));
            let pages: Vec<i64> = there.prepare("SELECT page FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page").map_err(why)?.query_map([date, line, shift], |r| r.get(0)).map_err(why)?.collect::<Sql<_>>().map_err(why)?;
            for page in pages {
                let key: PageKey = (date.into(), line.into(), shift.into(), page);
                if newer(stamp(&there, &key).map_err(why)?.as_ref(), stamp(hand, &key).map_err(why)?.as_ref()) {
                    take(&there, hand, &key)?;
                    told.pulled += 1;
                }
            }
            if told.pulled > 0 {
                told.shifts.push((date.into(), line.into(), shift.into()));
            }
        }
    }
    told.json(hand, false)
}
