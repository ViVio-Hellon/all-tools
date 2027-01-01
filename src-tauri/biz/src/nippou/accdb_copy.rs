//! VBA の 日報データ.accdb から、共有の日報データ(sqlite3)へ写す。元: `logic/accdb_copy.py` `services/accdb_copy.py`
//!
//! Access は読むだけ。共有のほうが新しいページは、上書きしない。写したあと、読み直して比べる

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{Datelike, Duration, NaiveDateTime, Timelike};
use regex::Regex;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value as J};

use super::dashboard::commas;
use super::desk::Desk;
use super::entry::clock::date_text;
use super::line_rename::{describe, ensure, is_file, saved_pages, tables, text_of, wipe, written, Check, Counts, Num, Place, DETAILS, HEADS};
use super::lots::day_of;
use super::push::{names, Paged, Write, BUSY, DETAIL, HEADER, PAGE, PAGES};
use super::settings_doors::suffix;
use super::shared_reports::is_sqlite;
use super::store::{raw, why, Done};
use crate::accdb::{Accdb, Cell};
use crate::connection::{file_state, open_rw};
use crate::line_names::{by_official, label, upgrade, DEFINITIONS};
use crate::log;
use crate::pyjson::py_repr;
use crate::pynum::{strip, Value};
use crate::pyos::{self, file_name};
use crate::pypath::path_text;
use crate::pystr::nfkc;
use crate::pytime::{iso_datetime, strptime};
use crate::source_db::quote_identifier as quote;
use crate::sqlite_toolkit::is_lock_error;

const NAME: &str = "nippou.services.accdb_copy";
const ADD: &str = "足す";
const UPDATE: &str = "新しくする";
const SAME: &str = "そのまま";
const KEEP: &str = "共有を残す";
const KINDS: [&str; 4] = [ADD, UPDATE, SAME, KEEP];
/// 残しておく控えの数
const BACKUPS: usize = 10;
const SQLITE: &[u8] = b"SQLite format 3\0";
const PAGE_SIZE: usize = 4096;
/// Access の暗号の列(Python の `int` が i64 に入らないとき)
const TOO_BIG: &str = "Python int too large to convert to SQLite INTEGER";

// ---------------------------------------------------------------- 値の読み方
fn rounded(at: NaiveDateTime) -> NaiveDateTime {
    let up = if at.nanosecond() >= 500_000_000 { Duration::seconds(1) } else { Duration::zero() };
    (at + up).with_nanosecond(0).unwrap_or(at)
}

/// 保存日時の字を、時刻に
fn when(text: &str) -> Option<NaiveDateTime> {
    const FORMS: [&str; 6] = ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S", "%Y/%m/%d %H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M", "%Y/%m/%d %H:%M"];
    let text = strip(text);
    FORMS.iter().find_map(|f| strptime(text, f)).or_else(|| iso_datetime(text).map(rounded))
}

fn iso(at: NaiveDateTime) -> String {
    at.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn saved_text(value: &Value) -> String {
    let text = text_of(value);
    when(&text).map_or_else(|| strip(&text).into(), iso)
}

fn normal_date(text: &str) -> String {
    let head = strip(text).replace('T', " ");
    let head = head.split(' ').next().unwrap_or("");
    let found = day_of(text).or_else(|| ["%Y/%m/%d", "%Y-%m-%d", "%Y.%m.%d"].iter().find_map(|f| strptime(head, f)).map(|d| d.date()));
    found.map_or_else(|| text.into(), date_text)
}

fn normal_shift(text: &str) -> String {
    let folded = nfkc(text);
    let folded = strip(&folded);
    if ["1直", "2直", "3直"].contains(&folded) { folded.into() } else { text.into() }
}

/// Access の値を、日時は字にして
fn plain(cell: &Cell) -> Value {
    match cell {
        Cell::Date(at) => Value::Text(iso(rounded(*at))),
        Cell::Big(n) => Value::Text(n.clone()),
        other => other.to_sqlite().unwrap_or(Value::Null),
    }
}

// ---------------------------------------------------------------- Access を読む
/// RC4(頭の隠し字をほどく)
fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j.into());
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter().map(|byte| {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(i.into(), j.into());
        byte ^ s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))]
    }).collect()
}

/// 読めない形なら、そのわけ。読めるなら空
fn format_problem(name: &str, data: &[u8]) -> String {
    let (at, head) = (format!("{name}({} バイト)", commas(&data.len().to_string())), &data[..data.len().min(PAGE_SIZE * 3)]);
    if data.is_empty() {
        return format!("{at} は空です。書きかけか、コピーに失敗したファイルです。VBA が書いている 日報データ.accdb を選び直してください。");
    }
    if head.starts_with(SQLITE) {
        return format!("{at} は sqlite3 のファイルです。写す元には、VBA が書いている Access のファイル(日報データ.accdb)を選んでください。");
    }
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"\xd0\xcf\x11\xe0") {
        return format!("{at} の中身は Access ではなく、Excel など Office の別の形です。");
    }
    let named = head.get(4..19).is_some_and(|n| n == b"Standard Jet DB" || n == b"Standard ACE DB");
    if !(head.starts_with(b"\0\x01\0\0") && named) {
        if head.iter().take(32).all(|b| *b == 0) {
            return format!("{at} は頭が 0 ばかりで、Access のファイルとして読めません。壊れているか、コピーの途中です。");
        }
        let hex: Vec<String> = head.iter().take(16).map(|b| format!("{b:02x}")).collect();
        return format!("{at} の中身は Access のファイルではないようです(頭の16バイト: {})。", hex.join(" "));
    }
    if head.get(0x14).is_none_or(|b| *b == 0) {
        return format!("{at} は Access 97 までの古い形(.mdb)なので読めません。Access で開いて .accdb の形に変えてから選んでください。");
    }
    if head.len() < PAGE_SIZE * 3 {
        return format!("{at} は途中で切れています(壊れているか、コピーの途中です)。");
    }
    if rc4(&[0xC7, 0xDA, 0x39, 0x6B], &head[0x18..0x18 + 128])[0x3E - 0x18..0x42 - 0x18] != [0; 4] {
        return format!("{at} は暗号化されている(パスワードが付いている)ので読めません。Access でパスワードを外した写しを作ってから選んでください。");
    }
    if head[2 * PAGE_SIZE] != 2 {
        return format!("{at} は表の一覧のページが読めません。暗号化されている(パスワードが付いている)か、壊れています。Access で開けるか確かめ、「データベースの最適化/修復」をしてから選び直してください。");
    }
    String::new()
}

/// Access の表1つ
struct Table {
    name: String,
    columns: Vec<String>,
    rows: Vec<Vec<Cell>>,
    defined: usize,
}

impl Table {
    fn has(&self, name: &str) -> Option<usize> {
        self.columns.iter().rposition(|c| c == name)
    }
    fn get<'a>(&self, row: &'a [Cell], name: &str) -> &'a Cell {
        self.has(name).map_or(&Cell::Null, |i| &row[i])
    }
    /// ページの値。列が2つあれば、空でないほう
    fn page(&self, row: &[Cell]) -> Option<i64> {
        let found = self.columns.iter().filter(|c| PAGES.contains(&c.as_str())).map(|c| self.get(row, c)).find(|c| **c != Cell::Null)?;
        whole(found)
    }
    fn key(&self, row: &[Cell]) -> Option<Place> {
        let page = self.page(row)?;
        let date = match self.get(row, "報告日") {
            Cell::Date(at) => date_text(at.date()),
            other => normal_date(&text_of(&plain(other))),
        };
        Some((date, normal_shift(&text_of(&plain(self.get(row, "直")))), Num::Int(page)))
    }
}

/// ページ・行の番号。整数でなければ None
fn whole(cell: &Cell) -> Option<i64> {
    match Num::of(&plain(cell)) {
        Num::Int(n) => Some(n),
        Num::Other(_) => None,
    }
}

fn read_source(path: &Path) -> Result<Vec<Table>, String> {
    static INSIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(MSys|~|f_[0-9A-Fa-f]{32}_)").unwrap());
    let name = file_name(path);
    let data = std::fs::read(path).map_err(|e| format!("{name} を開けませんでした({})。", pyos::open_text(&e, path)))?;
    let problem = format_problem(&name, &data);
    if !problem.is_empty() {
        return Err(problem);
    }
    let read = || -> crate::accdb::Read<Vec<Table>> {
        let db = Accdb::from_bytes(&path.display().to_string(), data)?;
        db.table_names(false)?.into_iter().filter(|n| !INSIDE.is_match(n)).map(|name| {
            let (columns, rows) = db.read_table(&name)?;
            Ok(Table { columns: columns.into_iter().map(|c| c.name).collect(), rows, defined: db.defined_rows(&name)? as usize, name })
        }).collect()
    };
    read().map_err(|e: crate::accdb::Broken| {
        log::error(NAME, &format!("写す元の Access を読めませんでした: {}\n{e}", path.display()));
        format!("{name} を読めませんでした({e})。暗号化されているか、壊れているかもしれません。")
    })
}

// ---------------------------------------------------------------- ラインごとにまとめる
/// 書く1行。`big` は sqlite3 に入らない数があるか
#[derive(Clone)]
struct Record {
    values: Vec<Value>,
    big: bool,
}

/// 型まで見て同じか(Python の `repr` で比べる)
fn exact(values: &[Value]) -> String {
    format!("{values:?}")
}

/// 写す1ページ
struct Sheet {
    head: Option<Record>,
    rows: BTreeMap<i64, Record>,
    saved: String,
    table: String,
}

impl Sheet {
    fn print(&self) -> (Option<String>, Vec<(i64, String)>) {
        (self.head.as_ref().map(|h| exact(&h.values)), self.rows.iter().map(|(n, r)| (*n, exact(&r.values))).collect())
    }
}

#[derive(Default)]
struct Source {
    line: String,
    tables: Vec<String>,
    pages: BTreeMap<Place, Sheet>,
    ambiguous: BTreeMap<Place, String>,
    others: usize,
    identical: usize,
    newer: usize,
    bad: usize,
    dropped: BTreeSet<String>,
    error: String,
}

/// 同じライン・同じ名前の、見出しの表と明細の表(見つけた順)
type Part<'a> = (&'a str, Vec<(bool, &'a Table)>);

/// 重なった行から、違う中身のものだけを残す。返すのは、減らした数も
fn distinct(found: Vec<Record>) -> (Vec<Record>, usize) {
    let (all, mut out) = (found.len(), Vec::<Record>::new());
    for one in found {
        let print = exact(&one.values);
        match out.iter_mut().find(|o| exact(&o.values) == print) {
            Some(had) => *had = one,
            None => out.push(one),
        }
    }
    let less = all - out.len();
    (out, less)
}

impl Source {
    fn record(&self, table: &Table, row: &[Cell], columns: &[&str], key: &Place, saved: &str) -> Record {
        let mut big = false;
        let values = columns.iter().map(|column| match *column {
            "報告日" => Value::Text(key.0.clone()),
            "ライン" => Value::Text(self.line.clone()),
            "直" => Value::Text(key.1.clone()),
            PAGE => key.2.value(),
            "行番号" => whole(table.get(row, column)).map_or(Value::Null, Value::Int),
            "保存日時" => Value::Text(saved.into()),
            column => {
                let cell = table.get(row, column);
                big |= matches!(cell, Cell::Big(_));
                plain(cell)
            }
        }).collect();
        Record { values, big }
    }

    /// 見出しを1つに決める。決められなければ Err
    fn pick_head(&mut self, key: &Place, found: Vec<Record>) -> Result<Option<Record>, ()> {
        let (mut unique, less) = distinct(found);
        self.identical += less;
        if unique.len() < 2 {
            return Ok(unique.pop());
        }
        let times: Vec<Option<NaiveDateTime>> = unique.iter().map(|r| when(&text_of(&r.values[HEADER.len() - 1]))).collect();
        let newest = times.iter().max().copied().flatten();
        if times.iter().all(Option::is_some) && times.iter().filter(|t| **t == newest).count() == 1 {
            self.newer += 1;
            return Ok(times.iter().position(|t| *t == newest).map(|i| unique.swap_remove(i)));
        }
        self.ambiguous.insert(key.clone(), format!("見出しが {} 行あり、中身が違います(保存日時でも新しいほうを決められません)", unique.len()));
        Err(())
    }

    fn read_pair(&mut self, pair: &[(bool, &Table)]) -> BTreeMap<Place, Sheet> {
        let mut heads: BTreeMap<Place, Vec<Record>> = BTreeMap::new();
        let mut details: BTreeMap<Place, Vec<(i64, Vec<Record>)>> = BTreeMap::new();
        let mut pair: Vec<&(bool, &Table)> = pair.iter().collect();
        pair.sort_by_key(|p| !p.0);
        for (head, table) in &pair {
            let known: &[&str] = if *head { &HEADER } else { &DETAIL };
            self.dropped.extend(table.columns.iter().filter(|c| !known.contains(&c.as_str()) && !PAGES.contains(&c.as_str())).cloned());
            for row in &table.rows {
                if upgrade(&text_of(&plain(table.get(row, "ライン")))) != self.line {
                    self.others += 1;
                    continue;
                }
                let number = if *head { Some(0) } else { whole(table.get(row, "行番号")) };
                let (Some(key), Some(number)) = (table.key(row), number) else {
                    self.bad += 1;
                    continue;
                };
                if *head {
                    let saved = saved_text(&plain(table.get(row, "保存日時")));
                    let record = self.record(table, row, &HEADER, &key, &saved);
                    heads.entry(key).or_default().push(record);
                    continue;
                }
                let record = self.record(table, row, &DETAIL, &key, "");
                let rows = details.entry(key).or_default();
                match rows.iter_mut().find(|r| r.0 == number) {
                    Some(had) => had.1.push(record),
                    None => rows.push((number, vec![record])),
                }
            }
        }
        let name = pair.first().map_or_else(String::new, |p| p.1.name.clone());
        let keys: BTreeSet<Place> = heads.keys().chain(details.keys()).cloned().collect();
        let mut pages = BTreeMap::new();
        'page: for key in keys {
            let Ok(head) = self.pick_head(&key, heads.remove(&key).unwrap_or_default()) else { continue };
            let mut rows = BTreeMap::new();
            for (number, found) in details.remove(&key).unwrap_or_default() {
                let (mut unique, less) = distinct(found);
                self.identical += less;
                if unique.len() > 1 {
                    self.ambiguous.insert(key.clone(), format!("行番号 {number} の明細が {} 行あり、中身が違います(どちらが正しいか決められません)", unique.len()));
                    continue 'page;
                }
                rows.extend(unique.pop().map(|r| (number, r)));
            }
            let saved = head.as_ref().map_or_else(String::new, |h| text_of(&h.values[HEADER.len() - 1]));
            pages.insert(key, Sheet { head, rows, saved, table: name.clone() });
        }
        pages
    }

    fn read(line: String, mut parts: Vec<Part>) -> Self {
        let mut out = Self { line, tables: parts.iter().flat_map(|p| &p.1).map(|t| t.1.name.clone()).collect(), ..Self::default() };
        if let Some((_, t)) = parts.iter().flat_map(|p| &p.1).find(|t| t.1.defined != t.1.rows.len()) {
            out.error = format!("Access の表 {} は、表の定義では {}行 ですが、読めたのは {}行 です。Access で「データベースの最適化/修復」をしてから、もう一度押してください(このラインは写していません)",
                t.name, commas(&t.defined.to_string()), commas(&t.rows.len().to_string()));
            return out;
        }
        parts.sort_by_key(|p| p.0);
        for (_, pair) in parts {
            for (key, page) in out.read_pair(&pair) {
                if out.ambiguous.contains_key(&key) {
                    continue;
                }
                let Some(had) = out.pages.get(&key) else {
                    out.pages.insert(key, page);
                    continue;
                };
                if had.print() == page.print() {
                    out.identical += 1;
                    continue;
                }
                match (when(&page.saved), when(&had.saved)) {
                    (Some(mine), Some(theirs)) if mine != theirs => {
                        out.newer += 1;
                        if mine > theirs {
                            out.pages.insert(key, page);
                        }
                    }
                    _ => {
                        let why = format!("{} と {} の両方にあり、中身が違います(保存日時でも新しいほうを決められません)", had.table, page.table);
                        out.pages.remove(&key);
                        out.ambiguous.insert(key, why);
                    }
                }
            }
        }
        out
    }
}

/// Access の中身。写すライン・知らないライン・ほかの表
#[derive(Default)]
struct Gathered {
    sources: Vec<Source>,
    unknown: Vec<(String, Vec<String>, usize)>,
    others: Vec<String>,
}

fn gather(tables: &[Table]) -> Gathered {
    let mut groups: Vec<(String, Vec<Part>)> = Vec::new();
    let mut out = Gathered::default();
    for table in tables {
        let split = [(HEADS, true), (DETAILS, false)].iter().find_map(|(p, head)| Some((table.name.strip_prefix(p)?, *head)));
        let Some((part, head)) = split else {
            out.others.push(table.name.clone());
            continue;
        };
        let line = upgrade(part);
        let at = groups.iter().position(|g| g.0 == line).unwrap_or_else(|| {
            groups.push((line, Vec::new()));
            groups.len() - 1
        });
        let parts = &mut groups[at].1;
        match parts.iter_mut().find(|p| p.0 == part) {
            Some(had) => had.1.push((head, table)),
            None => parts.push((part, vec![(head, table)])),
        }
    }
    for (line, parts) in groups {
        if by_official(&line).is_some() {
            out.sources.push(Source::read(line, parts));
            continue;
        }
        let all = || parts.iter().flat_map(|p| &p.1).map(|t| t.1);
        let pages: BTreeSet<Place> = all().flat_map(|t| t.rows.iter().filter_map(|r| t.key(r))).collect();
        out.unknown.push((line, all().map(|t| t.name.clone()).collect(), pages.len()));
    }
    out.sources.sort_by_key(|s| DEFINITIONS.iter().position(|d| d.official == s.line));
    out
}

// ---------------------------------------------------------------- 写し方を決める
/// 並べる順: 日 → 日付の字 → 直 → ページ
fn order(key: &Place) -> (i32, Place) {
    (day_of(&key.0).map_or(0, |d| d.num_days_from_ce()), key.clone())
}

fn sorted<'a>(keys: impl Iterator<Item = &'a Place>) -> Vec<&'a Place> {
    let mut all: Vec<&Place> = keys.collect();
    all.sort_by_cached_key(|k| order(k));
    all
}

#[derive(Default)]
struct Plan {
    pages: BTreeMap<Place, &'static str>,
    /// 保存日時を比べられなかった数
    unknown: usize,
}

impl Plan {
    fn of(source: &BTreeMap<Place, Sheet>, dest: &BTreeMap<Place, String>) -> Self {
        let mut out = Self::default();
        for (key, page) in source {
            let kind = match dest.get(key) {
                None => ADD,
                Some(theirs) => match (when(&page.saved), when(theirs)) {
                    (Some(a), Some(b)) if a > b => UPDATE,
                    (Some(a), Some(b)) if a == b => SAME,
                    (Some(_), Some(_)) => KEEP,
                    _ if page.saved == *theirs => SAME,
                    _ => {
                        out.unknown += 1;
                        KEEP
                    }
                },
            };
            out.pages.insert(key.clone(), kind);
        }
        out
    }
    fn count(&self, kind: &str) -> usize {
        self.pages.values().filter(|k| **k == kind).count()
    }
    fn keys(&self, kind: &str) -> Vec<&Place> {
        sorted(self.pages.iter().filter(|p| *p.1 == kind).map(|p| p.0))
    }
    /// 書くページ
    fn writes(&self) -> Vec<Place> {
        [ADD, UPDATE].iter().flat_map(|k| self.keys(k)).cloned().collect()
    }
}

/// ラインごとの結果
#[derive(Default)]
struct Line {
    line: String,
    tables: Vec<String>,
    pages: usize,
    rows: usize,
    counts: Map<String, J>,
    checked: String,
    error: String,
    notes: Vec<String>,
    skipped: Vec<String>,
    written: Vec<Place>,
}

impl Line {
    fn json(&self) -> J {
        json!({"line": self.line, "label": label(&self.line, ""), "tables": self.tables, "source_pages": self.pages, "source_rows": self.rows, "counts": self.counts,
            "checked": self.checked, "error": self.error, "notes": self.notes, "skipped": self.skipped})
    }
}

fn survey_line(conn: Option<&Connection>, src: &Source, tables: &BTreeSet<String>) -> Done<(Line, Plan)> {
    let mut out = Line { line: src.line.clone(), tables: src.tables.clone(), pages: src.pages.len(), rows: src.pages.values().map(|p| p.rows.len()).sum(), error: src.error.clone(), ..Line::default() };
    let plan = match conn.filter(|_| src.error.is_empty()) {
        Some(conn) => Plan::of(&src.pages, &saved_pages(conn, &src.line, tables)?),
        None => Plan::of(&src.pages, &BTreeMap::new()),
    };
    out.counts = KINDS.iter().map(|k| (k.to_string(), json!(plan.count(k)))).collect();
    if !src.error.is_empty() {
        return Ok((out, plan));
    }
    let mut note = |n: usize, text: String| if n > 0 { out.notes.push(text) };
    let keep = plan.count(KEEP);
    let blind = if plan.unknown > 0 { format!("(うち {}ページは保存日時を比べられませんでした)", plan.unknown) } else { String::new() };
    note(keep, format!("{keep}ページは共有の日報データのほうが新しい(このツールで共有へ保存した)ので、Access の中身では上書きしません{blind}"));
    note(src.others, format!("ライン列が「{}」でない行が {} 行あります(写していません)", src.line, src.others));
    note(src.identical, format!("まったく同じ行・ページが {} か所重なっていました(1つにして写します)", src.identical));
    note(src.newer, format!("同じページが2つあったものが {} か所あり、保存日時の新しいほうを写します", src.newer));
    note(src.ambiguous.len(), format!("同じページが重なっていて中身が違うので、{}ページは写していません(Access で直してから、もう一度押してください)", src.ambiguous.len()));
    note(src.bad, format!("ページ・行番号が数でない行が {} 行あります(写していません)", src.bad));
    note(src.dropped.len(), format!("このツールの表に無い列は写していません: {}", src.dropped.iter().map(String::as_str).collect::<Vec<_>>().join("・")));
    out.skipped = sorted(src.ambiguous.keys()).into_iter().map(|k| format!("{}: {}", describe(k, &src.line), src.ambiguous[k])).collect();
    Ok((out, plan))
}

// ---------------------------------------------------------------- 書く・比べる
/// ページの列が2つある表では、両方へ書く
fn spread(page: &Paged, columns: &[&str], values: &[Value]) -> (Vec<String>, Vec<Value>) {
    columns.iter().zip(values).flat_map(|(c, v)| {
        let to = if *c == PAGE { page.names() } else { vec![*c] };
        to.into_iter().map(|n| (n.to_string(), v.clone())).collect::<Vec<_>>()
    }).unzip()
}

fn write_line(conn: &Connection, src: &Source, plan: &Plan) -> Done<Check> {
    let pages = ensure(conn, &src.line)?;
    for key in plan.keys(UPDATE) {
        wipe(conn, &src.line, key, &pages)?;
    }
    let (mut expected, written_keys) = (Counts::new(), plan.writes());
    for key in &written_keys {
        let page = &src.pages[key];
        let heads = page.head.iter().map(|r| (&pages[0], &HEADER[..], r));
        for ((table, paged), columns, record) in heads.chain(page.rows.values().map(|r| (&pages[1], &DETAIL[..], r))) {
            if record.big {
                return Err(TOO_BIG.into());
            }
            let row: Vec<(&str, Value)> = columns.iter().copied().zip(record.values.iter().cloned()).collect();
            paged.insert(conn, table, &row).map_err(why)?;
        }
        expected.insert(key.clone(), (page.head.is_some(), page.rows.len() as i64));
    }
    let found = written(conn, &src.line, &pages)?;
    let check = Check::of(&expected, &found.into_iter().map(|(k, n)| (k, (n.0 == 1, n.1))).collect());
    let problems = if check.ok() { compare(conn, src, &written_keys)? } else { Vec::new() };
    if !problems.is_empty() {
        let more = if problems.len() > 3 { format!(" ほか{}件", problems.len() - 3) } else { String::new() };
        return Err(format!("書いた中身が Access と合いません({}{more})", problems[..problems.len().min(3)].join("・")));
    }
    Ok(check)
}

/// 共有から読み直して、Access と1つずつ比べる
fn compare(conn: &Connection, src: &Source, keys: &[Place]) -> Done<Vec<String>> {
    let mut problems = Vec::new();
    for (prefix, columns, what) in [(HEADS, &HEADER[..], "見出し"), (DETAILS, &DETAIL[..], "明細")] {
        let table = format!("{prefix}{}", src.line);
        let paged = Paged::read(conn, &table).map_err(why)?;
        let list = spread(&paged, columns, &vec![Value::Null; columns.len()]).0;
        let list: Vec<&str> = list.iter().map(String::as_str).collect();
        let mut read = conn.prepare(&format!("SELECT {} FROM {} WHERE {}", names(&list, ", "), quote(&table), paged.key())).map_err(why)?;
        for (i, key) in keys.iter().enumerate() {
            let values = [Value::Text(key.0.clone()), Value::Text(src.line.clone()), Value::Text(key.1.clone()), key.2.value()];
            let rows = read.query_map(params_from_iter(&values), |r| (0..list.len()).map(|i| r.get_ref(i).map(raw)).collect::<rusqlite::Result<Vec<_>>>()).and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>).map_err(why)?;
            let page = &src.pages[key];
            let wanted: Vec<&Record> = if prefix == HEADS { page.head.iter().collect() } else { page.rows.values().collect() };
            let mut got: Vec<String> = rows.iter().map(|r| exact(r)).collect();
            let mut want: Vec<String> = wanted.iter().map(|r| exact(&spread(&paged, columns, &r.values).1)).collect();
            got.sort();
            want.sort();
            if got != want {
                problems.push((i, format!("{} の{what}", describe(key, &src.line))));
            }
        }
    }
    problems.sort_by_key(|p| p.0);
    Ok(problems.into_iter().map(|p| p.1).collect())
}

/// 写す前の控え。古いものは消す
fn back_up(dest: &Path, now: NaiveDateTime) -> Result<PathBuf, String> {
    let (folder, name) = (dest.with_file_name("backup"), file_name(dest));
    pyos::make_dirs(&folder)?;
    let tail = suffix(&name);
    let head = format!("{}_写す前_", &name[..name.len() - tail.len()]);
    let target = folder.join(format!("{head}{}{tail}", now.format("%Y%m%d-%H%M%S")));
    std::fs::copy(dest, &target).map_err(|e| pyos::open_text(&e, if dest.exists() { &target } else { dest }))?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| {
        let name = file_name(p);
        name.strip_prefix(&head).is_some_and(|rest| rest.ends_with(&tail))
    }).collect();
    old.sort();
    for path in old.iter().take(old.len().saturating_sub(BACKUPS)) {
        if pyos::unlink(path).is_err() {
            log::warn(NAME, &format!("古い控えを消せませんでした: {}", path.display()));
        }
    }
    Ok(target)
}

fn not_sqlite(path: &Path) -> String {
    let mut head = Vec::new();
    match std::fs::File::open(path).and_then(|f| f.take(16).read_to_end(&mut head)) {
        Err(e) => format!("共有の日報データを開けません: {}", pyos::open_text(&e, path)),
        Ok(_) if !head.is_empty() && head != SQLITE => format!("共有の日報データ({})の中身が sqlite3 ではありません。写していません", file_name(path)),
        Ok(_) => String::new(),
    }
}

// ---------------------------------------------------------------- 結果
#[derive(Default)]
struct Report {
    dry_run: bool,
    source: String,
    dest: String,
    lines: Vec<Line>,
    unknown: Vec<(String, Vec<String>, usize)>,
    others: Vec<String>,
    error: String,
    backup: String,
    at: String,
}

impl Report {
    fn message(&self) -> String {
        if !self.error.is_empty() {
            return self.error.clone();
        }
        let total = |kind: &str| self.lines.iter().filter_map(|l| l.counts.get(kind)?.as_u64()).sum::<u64>();
        let (head, verb, renew) = if self.dry_run { ("下見しました(まだ写していません)", "足す", "新しくする") } else { ("写しました", "足した", "新しくした") };
        let mut text = format!("{head}: {verb} {}ページ・{renew} {}ページ・そのまま {}ページ", total(ADD), total(UPDATE), total(SAME));
        if total(KEEP) > 0 {
            text += &format!("・共有を残す {}ページ", total(KEEP));
        }
        if !self.unknown.is_empty() {
            text += &format!("。知らないライン(写さない): {}", self.unknown.iter().map(|u| format!("{} {}ページ", u.0, u.2)).collect::<Vec<_>>().join("・"));
        }
        let failed: Vec<&str> = self.lines.iter().filter(|l| !l.error.is_empty()).map(|l| l.line.as_str()).collect();
        if !failed.is_empty() {
            text += &format!("。写せなかったライン: {}", failed.join("・"));
        }
        text
    }
    /// 答えの番号と中身
    fn answer(&self) -> (u16, J) {
        let ok = self.error.is_empty() && self.lines.iter().all(|l| l.error.is_empty());
        let body = json!({"dry_run": self.dry_run, "ok": ok, "message": self.message(), "source": self.source, "dest": self.dest, "at": self.at, "error": self.error, "backup": self.backup, "kinds": KINDS,
            "lines": self.lines.iter().map(Line::json).collect::<Vec<_>>(), "unknown": self.unknown.iter().map(|u| json!({"line": u.0, "tables": u.1, "pages": u.2})).collect::<Vec<_>>(), "other_tables": self.others});
        (if ok { 200 } else if self.error.is_empty() { 207 } else { 409 }, body)
    }
}

impl Desk {
    fn accdb_paths(&self, source: &Path, dest: &Path) -> Result<(), String> {
        if !is_sqlite(dest) {
            return Err(format!("写す先(共有の日報データ)が Access のファイルです({})。写せるのは、共有の日報データが sqlite3 のときだけです", file_name(dest)));
        }
        if !is_file(source).map_err(|e| format!("ファイルに届きません: {e}"))? {
            return Err(format!("写す元のファイルが見つかりません: {}", source.display()));
        }
        let folder = dest.parent().unwrap_or(Path::new(""));
        if !folder.is_dir() {
            return Err(format!("共有の日報データの置き場所に届きません: {}", folder.display()));
        }
        let same = || Some(std::fs::canonicalize(source).ok()? == std::fs::canonicalize(dest).ok()?);
        if same() == Some(true) { Err("写す元と写す先が同じファイルです".into()) } else { Ok(()) }
    }

    /// 写す元を読んで、ラインごとにまとめる
    fn accdb_open(&self, dry_run: bool, source: &str, now: NaiveDateTime) -> (Report, PathBuf, Option<Vec<Source>>) {
        let (text, dest) = (strip(source).trim_matches('"'), self.conf.access_db());
        let given = if text.is_empty() {
            let name = self.conf.access_db_name();
            dest.with_file_name(format!("{}.accdb", &name[..name.len() - suffix(&name).len()]))
        } else {
            path_text(text).into()
        };
        let shown = if text.is_empty() { given.display().to_string() } else { text.into() };
        let mut report = Report { dry_run, source: shown, dest: dest.display().to_string(), at: iso(now), ..Report::default() };
        let read = self.accdb_paths(&given, &dest).and_then(|()| {
            report.source = given.display().to_string();
            read_source(&given)
        });
        match read {
            Ok(tables) => {
                let got = gather(&tables);
                (report.unknown, report.others) = (got.unknown, got.others);
                (report, dest, Some(got.sources))
            }
            Err(e) => {
                report.error = e;
                (report, dest, None)
            }
        }
    }

    /// 書かずに下見する
    pub(super) fn accdb_survey(&self, source: &str, now: NaiveDateTime) -> J {
        let (mut report, dest, sources) = self.accdb_open(true, source, now);
        let Some(sources) = sources else { return report.answer().1 };
        let look = || -> Done<Vec<Line>> {
            let conn = if file_state(&dest).map_err(|e| e.to_string())? { Some(self.copier.open(&dest)?) } else { None };
            let tables = conn.as_ref().map_or_else(|| Ok(BTreeSet::new()), tables)?;
            sources.iter().map(|s| survey_line(conn.as_ref(), s, &tables).map(|f| f.0)).collect()
        };
        match look() {
            Ok(lines) => report.lines = lines,
            Err(e) => {
                log::error(NAME, &format!("写す先を読めませんでした(下見)\n{e}"));
                report.error = format!("共有の日報データを読めませんでした: {e}");
            }
        }
        report.answer().1
    }

    pub(super) fn accdb_run(&self, source: &str, now: NaiveDateTime) -> (u16, J) {
        let (mut report, dest, sources) = self.accdb_open(false, source, now);
        if let Some(sources) = sources {
            if let Err(e) = copy_all(&mut report, &dest, &sources, now) {
                report.error = e;
            }
        }
        log::info("nippou.app.routes.settings", &format!("日報データ.accdb から写す: {}", report.message()));
        report.answer()
    }
}

/// 全部のラインを、1つの取引で写す。だめなら、そのわけ
fn copy_all(report: &mut Report, dest: &Path, sources: &[Source], now: NaiveDateTime) -> Result<(), String> {
    let existed = file_state(dest).map_err(|e| format!("{e}(何も写していません)"))?;
    let problem = if existed { not_sqlite(dest) } else { String::new() };
    if !problem.is_empty() {
        return Err(problem);
    }
    let conn = open_rw(dest, !existed, None, BUSY).map_err(|e| format!("{} を開けません: {e}", file_name(dest)))?;
    let mut deal = Write::new(&conn);
    let begun = deal.begin().map_err(why);
    if begun.as_ref().is_err_and(|e| is_lock_error(e)) {
        return Err(format!("ほかの PC が共有の日報データに書いている最中でした({}秒待ちました)。何も写していません。しばらくしてからもう一度押してください", BUSY.as_secs()));
    }
    let work = || -> Done<Result<(), String>> {
        begun?;
        let tables = tables(&conn)?;
        let mut planned = Vec::new();
        for src in sources {
            planned.push((src, survey_line(Some(&conn), src, &tables)?));
        }
        if existed && planned.iter().any(|p| !p.1 .1.writes().is_empty()) {
            match back_up(dest, now) {
                Ok(path) => report.backup = path.display().to_string(),
                Err(e) => {
                    report.lines = planned.into_iter().map(|p| p.1 .0).collect();
                    return Ok(Err(format!("写す前の控えを取れなかったので、写していません: {e}")));
                }
            }
        }
        for (number, (src, (mut line, plan))) in planned.into_iter().enumerate() {
            let writes = plan.writes();
            if line.error.is_empty() && !writes.is_empty() {
                let run = |sql: &str| conn.execute_batch(&format!("{sql} line{number}")).map_err(why);
                run("SAVEPOINT")?;
                let done = write_line(&conn, src, &plan).and_then(|check| {
                    line.checked = check.text();
                    if check.ok() { run("RELEASE") } else { Err(format!("写した数が合いません({})", check.text())) }
                });
                match done {
                    Ok(()) => line.written = writes,
                    Err(e) => {
                        run("ROLLBACK TO")?;
                        run("RELEASE")?;
                        log::error(NAME, &format!("写せませんでした line={}\n{e}", src.line));
                        line.error = format!("{e}(このラインは写していません)");
                    }
                }
            }
            log::info(NAME, &format!("日報データ.accdb から写す {}: {} {}", src.line, py_repr(&J::Object(line.counts.clone())), if line.error.is_empty() { &line.checked } else { &line.error }));
            report.lines.push(line);
        }
        Ok(Ok(()))
    };
    let done = work().and_then(|told| if told.is_ok() { deal.commit().map_err(why).map(|()| told) } else { Ok(told) });
    drop(conn);
    match done {
        Ok(told) => told?,
        Err(e) => {
            log::error(NAME, &format!("日報データ.accdb から写せませんでした\n{e}"));
            report.lines.clear();
            return Err(if is_lock_error(&e) {
                "ほかの PC が共有の日報データに書いている最中でした。何も写していません(しばらくしてからもう一度押してください)".into()
            } else {
                format!("共有の日報データに書けませんでした: {e}(何も写していません)")
            });
        }
    }
    verify(report, dest, sources).inspect_err(|e| log::warn(NAME, &format!("写したあとに開き直せませんでした: {e}"))).or(Ok(()))
}

/// 開き直して、もう一度比べる
fn verify(report: &mut Report, dest: &Path, sources: &[Source]) -> Done<()> {
    let conn = open_rw(dest, false, None, BUSY).map_err(|e| e.to_string())?;
    let backup = if report.backup.is_empty() { "なし" } else { &report.backup };
    for line in report.lines.iter_mut().filter(|l| l.error.is_empty() && !l.written.is_empty()) {
        let Some(src) = sources.iter().find(|s| s.line == line.line) else { continue };
        let problems = compare(&conn, src, &line.written)?;
        if !problems.is_empty() {
            line.error = format!("写したあとに読み直したら Access と合いませんでした({})。控え: {backup}", problems[..problems.len().min(3)].join("・"));
        }
    }
    Ok(())
}
