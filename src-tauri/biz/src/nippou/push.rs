//! 共有へ送る: 日報のページ・直ごとの集計・共有保存の履歴。直を消すときに、共有から消す
//! (元: `access_bridge/sqlite_backend.py` `access_bridge/pusher.py` `services/push_history.py`)
//!
//! - 何枚かを、1つの取引で入れ替える(消して入れ直す)。**同じ物を2度送っても、行は増えない**
//! - 途中で切れたら、その束は何も残らない。**手元DB の「送れた」の印は付けない**(結果を受けた日報が付ける)
//! - 書き先が Access のときは、表の形を変えない。その表に無い列へは書かない

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDateTime;
use nippou_core::day::ShiftSummary;
use nippou_core::stops::Kind;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

use super::shared_reports::{is_sqlite, table_name};
use super::store::{columns, tuple, Key, Outgoing, PageKey, Store, HISTORY};
use super::summary::first_file;
use super::text;
use crate::access_bridge::{sql_literal, AccessError, Runner};
use crate::accdb::{Accdb, Broken};
use crate::connection::{file_state, open_rw, OpenError};
use crate::log;
use crate::pynum::{strip, Value};
use crate::pyos::{self, file_name};
use crate::source_db::quote_identifier as quote;
use crate::sqlite_toolkit::{error_text, is_lock_error};

const NAME: &str = "nippou.access_bridge.sqlite_backend";
/// ページを送る仕事(ほかは、直の集計)
const PAGES_SENT: &str = "日報";
const PUSHER: &str = "nippou.access_bridge.pusher";
/// 共有のロックを待つ時間
pub(super) const BUSY: Duration = Duration::from_secs(10);

pub(super) const PAGE: &str = "頁";
pub(super) const PAGES: [&str; 2] = [PAGE, "ページ"];
const TEST: &str = "テスト";
const STOP45: [&str; 4] = ["S4", "TH4", "S5", "TH5"];
pub(super) const HEADER: [&str; 12] = ["報告日", "ライン", "直", PAGE, "担当者", "昼勤", "枚数", "重量Kg", "Lot数", "係数Lot数", "理由", "保存日時"];
pub(super) const DETAIL: [&str; 40] = [
    "報告日", "ライン", "直", PAGE, "行番号", "LOT", "ZAI", "SIZ", "KEN", "KZ", "KH", "SZ", "SH", "HIT", "AI", "MAI", "TUT", "VC", "ET", "S", "TH", "SS", "THS", "STH", "THT",
    "CON", "WEI", "TIM", "UNI", "Others1", "Others2", "Others3", "Others4", "Others5", "Others6", "係数", "S4", "TH4", "S5", "TH5",
];
const SUMMARY: [&str; 20] = [
    "報告日", "ライン", "直", "ページ数", "担当者", "昼勤", "理由", "枚数", "重量Kg", "Lot数", "係数Lot数", "作業時間分", "操業時間分", "管理ロス停止分", "突発停止分", "ハンドリング停止分",
    "稼働時間分", "稼働率", "生産性", "保存日時",
];
const LOTS: [&str; 31] = [
    "報告日", "ライン", "直", "ページ", "行番号", "ロット番号", "材調質", "寸法", "検入枚数", "開始時", "開始分", "終了時", "終了分", "作業人数", "合紙", "個装単位枚数", "梱包単位包数", "VC種別",
    "実績枚数", "実績重量Kg", "作業時間分", "単重", "係数処理ロット数", "用途コード", "用途名", "納入先", "包装仕様NO", "etc", "コイル縦割", "コイル横縦割", "保存日時",
];
const STOPS: [&str; 11] = ["報告日", "ライン", "直", "ページ", "行番号", "停止番号", "記号", "内訳", "分類", "時間分", "保存日時"];
const HISTORY_TABLE: &str = "T_共有保存履歴";

type Sql<T> = rusqlite::Result<T>;

fn t(v: &str) -> Value {
    Value::Text(v.into())
}

pub(super) fn names(list: &[&str], with: &str) -> String {
    list.iter().map(|c| quote(c)).collect::<Vec<_>>().join(with)
}

pub(super) fn create(conn: &Connection, table: &str, columns: &[&str], key: &[&str]) -> Sql<()> {
    conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {} ({}, PRIMARY KEY ({}))", quote(table), names(columns, ", "), names(key, ", ")))
}

/// 足りない列を、後ろに足す。足した列の名前。ページの列は足さない
pub fn add_columns(conn: &Connection, table: &str, wanted: &[&str]) -> Sql<Vec<String>> {
    let have = columns(conn, table)?;
    let paged = have.iter().any(|c| PAGES.contains(&c.as_str()));
    let added: Vec<String> = wanted.iter().filter(|c| !have.iter().any(|h| h == *c) && !(paged && PAGES.contains(c))).map(|c| c.to_string()).collect();
    for c in &added {
        conn.execute_batch(&format!("ALTER TABLE {} ADD COLUMN {}", quote(table), quote(c)))?;
    }
    Ok(added)
}

/// その表のページの列。前の版は「ページ」で作っていて、両方ある表もある(そのときは両方へ書く)
#[derive(Clone)]
pub(super) struct Paged(Vec<String>);

impl Paged {
    pub fn of(columns: &[String]) -> Self {
        Self(columns.iter().filter(|c| PAGES.contains(&c.as_str())).cloned().collect())
    }
    pub fn read(conn: &Connection, table: &str) -> Sql<Self> {
        columns(conn, table).map(|c| Self::of(&c))
    }
    pub fn names(&self) -> Vec<&str> {
        if self.0.is_empty() { vec![PAGE] } else { self.0.iter().map(String::as_str).collect() }
    }
    /// ページを読む式
    pub fn sql(&self) -> String {
        match self.names()[..] {
            [one] => quote(one),
            ref all => format!("COALESCE({})", names(all, ", ")),
        }
    }
    pub fn key(&self) -> String {
        format!("\"報告日\"=? AND \"ライン\"=? AND \"直\"=? AND {}=?", self.sql())
    }
    pub fn insert(&self, conn: &Connection, table: &str, row: &[(&str, Value)]) -> Sql<()> {
        let mut cells: Vec<(&str, &Value)> = Vec::new();
        for (name, value) in row {
            match *name {
                PAGE => cells.extend(self.names().into_iter().map(|n| (n, value))),
                n => cells.push((n, value)),
            }
        }
        insert(conn, table, cells)
    }
}

fn insert<'a>(conn: &Connection, table: &str, cells: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Sql<()> {
    let (columns, values): (Vec<&str>, Vec<&Value>) = cells.into_iter().unzip();
    conn.prepare_cached(&format!("INSERT INTO {} ({}) VALUES ({})", quote(table), names(&columns, ", "), vec!["?"; columns.len()].join(", ")))?.execute(params_from_iter(values)).map(|_| ())
}

fn key_values((date, line, shift, page): &PageKey) -> [Value; 4] {
    [t(date), t(line), t(shift), Value::Int(*page)]
}

/// 書く取引。**はじめの書き込みの手前で**鍵を取る(混んでいれば待つ)。終わりまで行かなければ、元に戻る
pub struct Write<'a> {
    conn: &'a Connection,
    begun: bool,
}

impl<'a> Write<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn, begun: false }
    }
    pub fn begin(&mut self) -> Sql<()> {
        if !self.begun {
            self.conn.execute_batch("BEGIN IMMEDIATE")?;
            self.begun = true;
        }
        Ok(())
    }
    pub fn commit(mut self) -> Sql<()> {
        if std::mem::take(&mut self.begun) {
            self.conn.execute_batch("COMMIT").inspect_err(|_| {
                let _ = self.conn.execute_batch("ROLLBACK");
            })?;
        }
        Ok(())
    }
}

impl Drop for Write<'_> {
    fn drop(&mut self) {
        if self.begun {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

// ------------------------------------------------------------------ 共有が sqlite3 のとき
/// 送り先と、表の名前
struct Target<'a> {
    given: &'a J,
    path: &'a Path,
    stamp: String,
}

impl<'a> Target<'a> {
    fn of(given: &'a J, now: NaiveDateTime) -> Self {
        Self { given, path: first_file(&given["dest"]["places"]), stamp: now.format("%Y-%m-%dT%H:%M:%S").to_string() }
    }
    fn table(&self, kind: &str, line: &str) -> String {
        table_name(text(&self.given["tables"], kind), line)
    }
    fn open(&self, create: bool) -> Result<Connection, OpenError> {
        open_rw(self.path, create, None, BUSY)
    }
}

fn write_page(conn: &Connection, page: &Outgoing, tables: &[String; 2], paged: &[Paged; 2], tested: bool, stamp: &str) -> Sql<usize> {
    let key = key_values(&page.key);
    for i in [1, 0] {
        conn.execute(&format!("DELETE FROM {} WHERE {}", quote(&tables[i]), paged[i].key()), params_from_iter(&key))?;
    }
    let values = key.iter().cloned().chain(page.head.iter().map(|v| t(v))).chain([t(stamp)]);
    let mut head: Vec<(&str, Value)> = HEADER.into_iter().zip(values).collect();
    if tested {
        head.push((TEST, if page.test { t("1") } else { Value::Null }));
    }
    paged[0].insert(conn, &tables[0], &head)?;
    for (row_no, cells) in &page.rows {
        let values = key.iter().cloned().chain([Value::Int(*row_no)]).chain(cells.iter().map(|v| t(v)));
        paged[1].insert(conn, &tables[1], &DETAIL.into_iter().zip(values).collect::<Vec<_>>())?;
    }
    Ok(page.rows.len() + 1)
}

/// 何枚かを、1回開いて1回で確定する。入れた行の数
fn write_pages(conn: &Connection, to: &Target, pages: &[Outgoing]) -> Sql<usize> {
    let (mut write, mut made, mut rows) = (Write::new(conn), HashMap::<&str, ([String; 2], [Paged; 2], bool)>::new(), 0);
    for page in pages {
        let line = page.key.1.as_str();
        if !made.contains_key(line) {
            let tables = ["header", "detail"].map(|kind| to.table(kind, line));
            create(conn, &tables[0], &HEADER, &["報告日", "ライン", "直", PAGE])?;
            create(conn, &tables[1], &DETAIL, &["報告日", "ライン", "直", PAGE, "行番号"])?;
            add_columns(conn, &tables[1], &DETAIL)?;
            let paged = [Paged::read(conn, &tables[0])?, Paged::read(conn, &tables[1])?];
            let tested = columns(conn, &tables[0])?.iter().any(|c| c == TEST);
            made.insert(line, (tables, paged, tested));
        }
        let (tables, paged, tested) = made.get_mut(line).unwrap();
        if page.test && !*tested {
            add_columns(conn, &tables[0], &[TEST])?;
            *tested = true;
            log::info(NAME, &format!("共有の {} にテストの印の列を足しました", tables[0]));
        }
        write.begin()?;
        rows += write_page(conn, page, tables, paged, *tested, &to.stamp)?;
    }
    write.commit()?;
    Ok(rows)
}

/// うまくいかなかったときの答え
fn failure(message: String) -> J {
    json!({"ok": false, "locked": is_lock_error(&message), "message": message})
}

/// 1回開いて、`work` をする。答えの `ok` が偽なら、何も書いていない
fn once(to: &Target, what: &str, keys: &J, work: impl FnOnce(&Connection) -> Sql<usize>) -> J {
    let conn = match to.open(true) {
        Ok(conn) => conn,
        Err(e) => return failure(format!("{} を開けません: {e}", file_name(to.path))),
    };
    match work(&conn) {
        Ok(rows) => {
            let (what, unit) = if what == PAGES_SENT { ("sqlite3", "pages") } else { (what, "shifts") };
            log::info(NAME, &format!("push ok ({what}) {unit}={} rows={rows}", keys.as_array().map_or(0, Vec::len)));
            json!({"ok": true, "rows": rows})
        }
        Err(e) => {
            let e = error_text(&e);
            let keys: Vec<String> = keys.as_array().into_iter().flatten().filter_map(J::as_array).map(|k| tuple(k)).collect();
            log::warn(NAME, &format!("{}の反映に失敗しました keys=[{}]: {e}", if what == PAGES_SENT { "sqlite3 へ" } else { what }, keys.join(", ")));
            failure(e)
        }
    }
}

pub fn page_keys(list: &J) -> Vec<PageKey> {
    let part = |k: &J, i: usize| k[i].as_str().unwrap_or("").to_string();
    list.as_array().into_iter().flatten().map(|k| (part(k, 0), part(k, 1), part(k, 2), k[3].as_i64().unwrap_or(0))).collect()
}

pub fn shift_keys(list: &J) -> Vec<Key> {
    page_keys(list).into_iter().map(|(a, b, c, _)| (a, b, c)).collect()
}

/// 直の集計と、稼働・操業・率・生産性
type Summed = (ShiftSummary, [f64; 4]);

fn write_summaries(conn: &Connection, to: &Target, shifts: &[(Key, Summed)]) -> Sql<usize> {
    let (mut write, mut rows) = (Write::new(conn), 0);
    for (key, (sum, [operating, operation, rate, productivity])) in shifts {
        let tables = ["summary", "lots", "stops"].map(|kind| to.table(kind, &key.1));
        let shift = ["報告日", "ライン", "直"];
        create(conn, &tables[0], &SUMMARY, &shift)?;
        create(conn, &tables[1], &LOTS, &["報告日", "ライン", "直", "ページ", "行番号"])?;
        create(conn, &tables[2], &STOPS, &["報告日", "ライン", "直", "ページ", "行番号", "停止番号"])?;
        write.begin()?;
        for table in tables.iter().rev() {
            conn.execute(&format!("DELETE FROM {} WHERE \"報告日\"=? AND \"ライン\"=? AND \"直\"=?", quote(table)), [&key.0, &key.1, &key.2])?;
        }
        let (f, n, stamp) = (Value::Float, |v: u32| Value::Int(v.into()), || t(&to.stamp));
        let head = [t(&key.0), t(&key.1), t(&key.2)];
        let put = |table: &str, columns: &[&str], rest: Vec<Value>| {
            let all: Vec<Value> = head.iter().cloned().chain(rest).collect();
            insert(conn, table, columns.iter().copied().zip(&all))
        };
        put(&tables[0], &SUMMARY, vec![
            Value::Int(sum.pages as i64), t(&sum.worker), t(&sum.day_shift), t(&sum.reason), f(sum.quantity), f(sum.weight_kg), Value::Int(sum.lot_count as i64), f(sum.coefficient_lot_count), f(sum.work_minutes), f(*operation),
            // この表に「その他」の欄は無い。管理ロスに足して送る
            f(sum.management_loss + sum.other_stop), f(sum.sudden_stop), f(sum.handling_stop), f(*operating), f(*rate), f(*productivity), stamp(),
        ])?;
        rows += 1;
        for d in &sum.lots {
            let clock = |v: Option<i64>| v.map_or(Value::Null, Value::Int);
            put(&tables[1], &LOTS, vec![
                n(d.page), n(d.row_no), t(&d.lot_no), t(&d.material_condition), t(&d.dimension), f(d.incoming_quantity), clock(d.start_hour), clock(d.start_minute), clock(d.end_hour), clock(d.end_minute),
                f(d.worker_count), t(&d.interleaf), f(d.packing_quantity), f(d.packing_package_count), t(&d.vc_type), f(d.actual_quantity), f(d.actual_weight), f(d.work_time), f(d.unit_weight), f(d.coefficient_lot_count),
                t(&d.purpose_code), t(&d.purpose_name), t(&d.delivery_destination), t(&d.packing_spec_no), t(&d.etc), t(&d.coil_vertical_split), t(&d.coil_horizontal_split), stamp(),
            ])?;
            for s in &d.stops {
                let kind = if s.kind == Kind::Other { Kind::Management } else { s.kind };
                put(&tables[2], &STOPS, vec![n(d.page), n(d.row_no), n(s.no), t(&s.code), t(&s.reason), t(kind.name()), f(s.minutes), stamp()])?;
            }
            rows += 1 + d.stops.len();
        }
    }
    write.commit()?;
    Ok(rows)
}

fn has_table(conn: &Connection, table: &str) -> Sql<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)", [table], |r| r.get(0))
}

/// そのページの行だけを共有から消す。**1つの取引で。** 開けなければ何もしない
fn remove(to: &Target, pages: &[PageKey], shifts: &[Key]) -> J {
    let refused = |error: String, missing: bool| json!({"ok": false, "missing": missing, "error": error});
    match file_state(to.path) {
        Ok(true) => {}
        Ok(false) => return refused(format!("共有の日報データ {} がありません: {}", file_name(to.path), text(&to.given["dest"], "shown")), true),
        Err(e) => return refused(format!("共有の日報データを読めません(届かない・開けない): {e}"), false),
    }
    let conn = match to.open(false) {
        Ok(conn) => conn,
        Err(e @ OpenError::Unreadable(_)) => return refused(format!("共有の日報データを読めません(届かない・開けない): {e}"), false),
        Err(e) => return refused(format!("共有の日報データを開けません: {e}"), false),
    };
    let work = || -> Sql<[usize; 3]> {
        let (mut write, mut gone) = (Write::new(&conn), [0; 3]);
        write.begin()?;
        for key in pages {
            for (i, kind) in ["detail", "header"].into_iter().enumerate() {
                let table = to.table(kind, &key.1);
                if has_table(&conn, &table)? {
                    gone[i] += conn.execute(&format!("DELETE FROM {} WHERE {}", quote(&table), Paged::read(&conn, &table)?.key()), params_from_iter(key_values(key)))?;
                }
            }
        }
        for (date, line, shift) in shifts {
            for table in ["summary", "lots", "stops"].map(|kind| to.table(kind, line)) {
                if has_table(&conn, &table)? {
                    gone[2] += conn.execute(&format!("DELETE FROM {} WHERE \"報告日\"=? AND \"ライン\"=? AND \"直\"=?", quote(&table)), [date, line, shift])?;
                }
            }
        }
        write.commit()?;
        Ok(gone)
    };
    match work() {
        Ok([detail, header, summary]) => {
            log::info(NAME, &format!("共有から消しました pages={} 見出し={header} 明細={detail} 集計={summary}", pages.len()));
            json!({"ok": true, "missing": false, "error": "", "header_rows": header, "detail_rows": detail, "summary_rows": summary})
        }
        Err(e) => {
            let e = error_text(&e);
            log::warn(NAME, &format!("共有から消せませんでした(何も消していません): {e}"));
            refused(format!("共有から消せませんでした(何も消していません): {e}"), false)
        }
    }
}

/// まだ写していない「押した記録」を、共有の T_共有保存履歴 へ。写した記録の番号
fn share(to: &Target, store: &Store) -> Result<Vec<String>, String> {
    if !is_sqlite(to.path) || !to.path.exists() {
        return Ok(Vec::new());
    }
    let rows = store.unshared_history()?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let conn = match to.open(false) {
        Ok(conn) => conn,
        Err(e) => {
            log::warn("nippou.services.push_history", &format!("共有保存の履歴を写せません({} を開けない): {e}", to.path.display()));
            return Ok(Vec::new());
        }
    };
    let columns = HISTORY.map(|(_, name)| name);
    let work = || -> Sql<()> {
        let mut write = Write::new(&conn);
        create(&conn, HISTORY_TABLE, &columns, &["ID"])?;
        add_columns(&conn, HISTORY_TABLE, &columns)?;
        write.begin()?;
        for row in &rows {
            conn.execute(&format!("INSERT OR REPLACE INTO {} ({}) VALUES ({})", quote(HISTORY_TABLE), names(&columns, ", "), vec!["?"; 14].join(", ")), params_from_iter(row))?;
        }
        write.commit()
    };
    if let Err(e) = work() {
        log::warn("nippou.services.push_history", &format!("共有保存の履歴を写せませんでした(次の保存で写します): {}", error_text(&e)));
        return Ok(Vec::new());
    }
    Ok(rows.iter().map(|r| r[0].py_str()).collect())
}

// ------------------------------------------------------------------ 共有が Access のとき
/// 書き先の表の列。**1回の「共有へ保存」で1回だけ読む**(大きいファイルなので)
enum Shape {
    Tables(HashMap<String, Vec<String>>),
    /// 形を読めない・ファイルが無い。VBA の形とみなす
    Vba,
    /// いまは開けない(切れた・掴まれている)。表の形は分からない
    Unread(String),
}

/// 表1つの列。`None` は VBA の形(`頁`・④⑤とテストの印は無い)
struct Table<'a>(Option<&'a Vec<String>>);

impl Table<'_> {
    fn paged(&self) -> Paged {
        Paged(self.0.map(|c| Paged::of(c).0).filter(|p| !p.is_empty()).unwrap_or_else(|| vec![PAGE.into()]))
    }
    fn has(&self, column: &str) -> bool {
        self.0.map_or(!STOP45.contains(&column) && column != TEST, |c| c.iter().any(|n| n == column))
    }
    fn place(&self, (date, line, shift, page): &PageKey) -> String {
        let lit = |v: &str| sql_literal(v, "TEXT");
        format!("[報告日]={} AND [ライン]={} AND [直]={} AND [{}]={page}", lit(date), lit(line), lit(shift), self.paged().names()[0])
    }
    fn insert(&self, name: &str, cells: &[(&str, String)]) -> String {
        let (mut columns, mut values) = (Vec::new(), Vec::new());
        let paged = self.paged();
        for (column, value) in cells {
            let put = if *column == PAGE { paged.names() } else if self.has(column) { vec![*column] } else { vec![] };
            for c in put {
                columns.push(format!("[{c}]"));
                values.push(value.as_str());
            }
        }
        format!("INSERT INTO [{name}] ({}) VALUES ({})", columns.join(","), values.join(","))
    }
}

impl Shape {
    fn read(path: &Path) -> Self {
        let vba = |e: &str| {
            log::warn(PUSHER, &format!("書き先の Access の表の列を読めませんでした(VBA の形とみなします) {}: {e}", path.display()));
            Self::Vba
        };
        let tables = || -> Result<HashMap<String, Vec<String>>, Broken> {
            let db = Accdb::open(path)?;
            db.table_names(false)?.into_iter().map(|name| Ok((name.clone(), db.columns(&name)?.into_iter().map(|c| c.name).collect()))).collect()
        };
        match tables() {
            Ok(found) => Self::Tables(found),
            Err(Broken::Os(e)) if e.kind() == std::io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir) => vba(&pyos::open_text(&e, path)),
            Err(Broken::Os(e)) => {
                let e = pyos::open_text(&e, path);
                log::warn(PUSHER, &format!("書き先の Access の表の列を読めませんでした(開けない。④⑤のあるページは今回は送りません) {}: {e}", path.display()));
                Self::Unread(e)
            }
            Err(Broken::Shape(e) | Broken::Cut(e)) => vba(&e),
        }
    }
    /// `turn` は、1回の「共有へ保存」の番号
    fn of(path: &Path, turn: &str) -> Arc<Self> {
        static KNOWN: Mutex<Option<(PathBuf, String, Arc<Shape>)>> = Mutex::new(None);
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        match &*known {
            Some((p, n, shape)) if p == path && n == turn => shape.clone(),
            _ => {
                let shape = Arc::new(Self::read(path));
                *known = Some((path.into(), turn.into(), shape.clone()));
                shape
            }
        }
    }
    fn table(&self, name: &str) -> Table<'_> {
        Table(if let Self::Tables(all) = self { all.get(name) } else { None })
    }
}

/// 1ページを入れ替える文
fn statements(to: &Target, shape: &Shape, page: &Outgoing) -> Vec<String> {
    let lit = |v: &str| sql_literal(v, "TEXT");
    let (key, [header, detail]) = (&page.key, ["header", "detail"].map(|kind| to.table(kind, &page.key.1)));
    let (head, rows) = (shape.table(&header), shape.table(&detail));
    let id = [lit(&key.0), lit(&key.1), lit(&key.2), key.3.to_string()];
    let values = id.iter().cloned().chain(page.head.iter().map(|v| lit(v))).chain(["Now()".to_string()]);
    let mut cells: Vec<(&str, String)> = HEADER.into_iter().zip(values).collect();
    if head.0.is_some() {
        cells.push((TEST, if page.test { lit("1") } else { "NULL".into() }));
    }
    let mut out = vec![format!("DELETE FROM [{header}] WHERE {}", head.place(key)), head.insert(&header, &cells), format!("DELETE FROM [{detail}] WHERE {}", rows.place(key))];
    out.extend(page.rows.iter().map(|(row_no, cells)| {
        let values = id.iter().cloned().chain([row_no.to_string()]).chain(cells.iter().map(|v| lit(v)));
        rows.insert(&detail, &DETAIL.into_iter().zip(values).collect::<Vec<_>>())
    }));
    out
}

const NO_TEST: &str = "共有の日報データ(Access)の見出しの表にテストの印の列「テスト」が無いので、テストの直のページは共有へ送っていません(Access の表には列を足しません)";
const UNREAD: &str = "書き先の Access のファイルを開けず、表に作業停止④⑤の列があるか確かめられなかったので、④⑤を打ったこのページは送っていません";

fn told(done: Result<(), AccessError>) -> J {
    match done {
        Ok(()) => json!({"ok": true}),
        Err(e) => json!({"ok": false, "kind": e.kind.name(), "number": e.number, "message": e.message, "raw": e.raw_stderr}),
    }
}

/// 1ページを Access へ。`dropped`: ④⑤の列が無くて、④⑤だけ書けなかった
fn to_access(to: &Target, runner: &Runner, page: &Outgoing) -> J {
    let shape = Shape::of(to.path, text(to.given, "turn"));
    let extra = page.rows.iter().any(|(_, c)| c[31..].iter().any(|v| !strip(v).is_empty()));
    if let (Shape::Unread(why), true) = (&*shape, extra) {
        return json!({"ok": false, "held": format!("{UNREAD}(未送信のまま残しました。次の共有へ保存で送ります: {why})"), "dropped": false});
    }
    if page.test && !shape.table(&to.table("header", &page.key.1)).has(TEST) {
        return json!({"ok": false, "held": format!("{NO_TEST}(未送信のまま残しました)"), "dropped": false});
    }
    let mut out = told(run(to, runner, &statements(to, &shape, page)));
    out["dropped"] = json!(extra && out["ok"] == true && !STOP45.iter().all(|c| shape.table(&to.table("detail", &page.key.1)).has(c)));
    out
}

fn run(to: &Target, runner: &Runner, statements: &[String]) -> Result<(), AccessError> {
    let done = runner.push(to.path, statements);
    if done.success { Ok(()) } else { Err(done.error.unwrap_or_else(|| AccessError::unknown(done.text))) }
}

/// Access からページを消す。集計の表は Access には無い
fn remove_access(to: &Target, runner: &Runner, pages: &[PageKey]) -> J {
    let shape = Shape::read(to.path);
    if let Shape::Unread(why) = &shape {
        return json!({"ok": false, "unread": why});
    }
    let all: Vec<String> = pages.iter().flat_map(|key| ["detail", "header"].map(|kind| {
        let table = to.table(kind, &key.1);
        format!("DELETE FROM [{table}] WHERE {}", shape.table(&table).place(key))
    })).collect();
    told(run(to, runner, &all))
}

// ------------------------------------------------------------------ 頼みを受ける
pub fn answer(given: &J, now: NaiveDateTime) -> Result<J, String> {
    answer_with(given, now, &Runner::default())
}

pub fn answer_with(given: &J, now: NaiveDateTime, runner: &Runner) -> Result<J, String> {
    let to = Target::of(given, now);
    let store = || Store::open(first_file(&given["places"]));
    let keys = &given["keys"];
    match text(given, "act") {
        "pages" => {
            let store = store()?;
            let pages: Vec<Outgoing> = page_keys(keys).iter().filter_map(|k| store.outgoing(k).transpose()).collect::<Result<_, _>>()?;
            drop(store);
            let sent: Vec<&PageKey> = pages.iter().map(|p| &p.key).collect();
            let mut out = match &pages[..] {
                [] => json!({"ok": true, "rows": 0}),
                [page] if !is_sqlite(to.path) => to_access(&to, runner, page),
                _ if !is_sqlite(to.path) => return Err("Access へは1ページずつ送ります".into()),
                _ => once(&to, PAGES_SENT, &json!(sent), |conn| write_pages(conn, &to, &pages)),
            };
            out["sent"] = json!(sent);
            Ok(out)
        }
        "summaries" => {
            let store = store()?;
            // 集計の無い直しか無ければ、書き先を開かない
            let shifts: Vec<(Key, Summed)> = shift_keys(keys).into_iter().filter_map(|k| store.kept_shift(&k).map(|s| Some((k, s?))).transpose()).collect::<Result<_, _>>()?;
            drop(store);
            if shifts.is_empty() {
                return Ok(json!({"ok": true, "rows": 0}));
            }
            Ok(once(&to, "集計", keys, |conn| write_summaries(conn, &to, &shifts)))
        }
        "remove" if is_sqlite(to.path) => Ok(remove(&to, &page_keys(keys), &shift_keys(&given["shifts"]))),
        "remove" => Ok(remove_access(&to, runner, &page_keys(keys))),
        "history" => Ok(json!({"shared": share(&to, &store()?)?})),
        "standard" => super::standard_push::flush(given, &store()?, first_file(&given["standard"]), &to.stamp),
        other => Err(format!("知らない仕事です: {other}")),
    }
}
