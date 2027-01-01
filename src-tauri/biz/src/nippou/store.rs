//! 日報の手元DB を読む(元: `db/repository.py` の、月の書き出しと集計が使うところ)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use chrono::NaiveDateTime;
use nippou_core::csv::Month;
use nippou_core::date::Date;
use nippou_core::day::{Lot, ShiftSummary, Stop};
use nippou_core::sheet::{self, Detail};
use nippou_core::stops::Kind;
use rusqlite::backup::Backup;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, Row};
use serde_json::{json, Value as J};
use sha1::{Digest, Sha1};

use super::shift::ShiftRow;
use super::entry::{around, checks};
use crate::connection::{self, OpenError};
use crate::line_names;
use crate::pynum::{Value, strip};
use crate::sqlite_toolkit::error_text;

/// 失敗のわけ(Python の `str(exc)` と同じ文)
pub type Done<T> = Result<T, String>;

/// 手元DB の表(元: `db/schema.py` の `DDL`)
const SCHEMA: &str = include_str!("../texts/nippou_schema.sql");
/// あとから足した列(元: `db/schema.py` の `ADDED_COLUMNS`)
const ADDED: [(&str, &str); 20] = [
    ("daily_detail", "hiki_no TEXT"), ("daily_detail", "box_course TEXT"), ("daily_detail", "reason TEXT"), ("daily_detail", "break_range TEXT"), ("packing_stop_detail", "break_range TEXT"),
    ("packing_report", "other_stop_total REAL"), ("daily_detail", "s4 TEXT"), ("daily_detail", "th4 TEXT"), ("daily_detail", "s5 TEXT"), ("daily_detail", "th5 TEXT"),
    ("daily_header", "content_hash TEXT"), ("daily_header", "synced_hash TEXT"), ("packing_report", "content_hash TEXT"), ("packing_report", "synced_hash TEXT"), ("daily_header", "saved_pc TEXT"),
    ("daily_header", "base_hash TEXT"), ("daily_header", "test_mark INTEGER NOT NULL DEFAULT 0"), ("shift_config", "target_lines TEXT"), ("shift_config", "early_min INTEGER"), ("shift_config", "overtime_min INTEGER"),
];

/// 表をそろえる(元: `db/schema.py` の `ensure_schema`)。無い表・無い列を足し、前のライン名を正規へ直す
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    for (table, column) in ADDED {
        let name = column.split(' ').next().unwrap_or("");
        if !columns(conn, table)?.iter().any(|c| c == name) {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column}"))?;
        }
    }
    conn.execute_batch("DROP TABLE IF EXISTS daily_summary; DROP TABLE IF EXISTS daily_stop_summary")?;
    if conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? >= 1 {
        return Ok(());
    }
    let keyed: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    conn.pragma_update(None, "foreign_keys", 0)?;
    let renamed = (|| {
        let tx = conn.unchecked_transaction()?;
        let tables: Vec<String> = tx.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for table in tables {
            for column in columns(&tx, &table)?.iter().filter(|c| matches!(c.as_str(), "line" | "line_name")) {
                for d in line_names::DEFINITIONS.iter().filter(|d| d.official != d.old) {
                    tx.execute(&format!("UPDATE OR IGNORE \"{table}\" SET \"{column}\"=? WHERE \"{column}\"=?"), [d.official, d.old])?;
                }
            }
        }
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()
    })();
    conn.pragma_update(None, "foreign_keys", keyed)?;
    renamed
}

/// 表の列の名前
pub fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT name FROM pragma_table_info(?)")?.query_map([table], |r| r.get(0))?.collect()
}

const SHIFTS: [&str; 4] = ["1直", "2直", "3直", "日勤"];

/// 直の並び。知らない直は、あとに名前の順
pub fn shift_key(shift: &str) -> (usize, &str) {
    (SHIFTS.iter().position(|s| *s == shift).unwrap_or(99), shift)
}

/// Python の組の書き方(`('2026年8月1日', '機側', '1直')`)。ログの文をそろえる
pub fn tuple(items: &[J]) -> String {
    format!("({})", items.iter().map(crate::pyjson::py_repr).collect::<Vec<_>>().join(", "))
}
pub fn shift_text(k: &Key) -> String {
    tuple(&[json!(k.0), json!(k.1), json!(k.2)])
}
pub fn page_text(k: &PageKey) -> String {
    tuple(&[json!(k.0), json!(k.1), json!(k.2), json!(k.3)])
}

pub fn why(e: rusqlite::Error) -> String {
    error_text(&e)
}

/// 手元DB のページ1枚の見出し
pub struct Page {
    pub line: String,
    pub report_date: String,
    pub shift: String,
    pub page: i64,
    pub dirty: bool,
}

/// 直を指す (作業日, ライン, 直)
pub type Key = (String, String, String);

/// 残してある集計1直ぶん。稼働率などは、作ったときの値のまま
#[derive(Clone)]
pub struct Kept {
    pub date: Date,
    pub sum: ShiftSummary,
    pub operating: f64,
    pub operation: f64,
    pub rate: f64,
    pub productivity: f64,
}

impl Kept {
    pub fn new(date: Date, sum: ShiftSummary) -> Self {
        Self { date, operating: sum.operating_minutes(), operation: sum.operational_minutes(), rate: sum.operating_rate(), productivity: sum.productivity(), sum }
    }
    pub fn key(&self) -> Key {
        (self.sum.report_date.clone(), self.sum.line.clone(), self.sum.shift.clone())
    }
}

pub struct Store {
    conn: Connection,
}

/// 共有へ送る1ページ
pub struct Outgoing {
    pub key: PageKey,
    /// 見出しの欄: 担当者・昼勤・枚数・重量・Lot数・係数Lot数・理由
    pub head: [String; 7],
    pub test: bool,
    /// (行番号, [`OUT_CELLS`] の順の値)
    pub rows: Vec<(i64, [String; 35])>,
}

/// 共有へ送る明細の欄(手元の名前)。並びは共有の表の列の順
pub const OUT_CELLS: [&str; 35] = [
    "lot", "zai", "siz", "ken", "kz", "kh", "sz", "sh", "hit", "ai", "mai", "tut", "vc", "et", "s", "th", "ss", "ths", "sth", "tht", "con", "wei", "tim", "uni",
    "others1", "others2", "others3", "others4", "others5", "others6", "keisu", "s4", "th4", "s5", "th5",
];

/// ほかのラインの控えを読む道具。**控えには書かない**
fn copy_of(path: &Path) -> Result<Connection, OpenError> {
    let from = connection::connect_readonly(path, Duration::from_secs(10))?;
    let mut conn = Connection::open_in_memory()?;
    Backup::new(&from, &mut conn)?.step(-1)?;
    ensure_schema(&conn)?;
    Ok(conn)
}

/// ページの見出しのうち、探す・並べるのに要るもの
#[derive(Clone)]
pub struct Head {
    pub report_date: String,
    pub line: String,
    pub shift: String,
    pub page: i64,
    pub worker: String,
    /// まだ共有へ送っていない
    pub dirty: bool,
    pub test: bool,
}

pub type PageKey = (String, String, String, i64);

/// 紙に載る明細の欄(手元の名前)。共有の列は、この大文字
pub const SHEET_CELLS: [&str; 26] = ["lot", "zai", "siz", "ken", "kz", "kh", "sz", "sh", "hit", "ai", "mai", "tut", "vc", "et", "s", "th", "ss", "ths", "sth", "tht", "s4", "th4", "s5", "th5", "con", "wei"];

/// 紙の明細1行
pub struct SheetRow {
    pub row_no: i64,
    /// [`SHEET_CELLS`] の順
    pub cells: [String; 26],
}

impl SheetRow {
    pub fn get(&self, name: &str) -> &str {
        SHEET_CELLS.iter().position(|c| *c == name).map_or("", |i| &self.cells[i])
    }
}

/// 紙1枚の中身。数も、打ってある字のまま
#[derive(Default)]
pub struct Sheet {
    pub report_date: String,
    pub line: String,
    pub shift: String,
    pub page: i64,
    pub worker: String,
    pub day_shift: String,
    pub count: String,
    pub weight_kg: String,
    pub lot_count: String,
    pub coefficient_lot_count: String,
    pub reason: String,
    pub details: Vec<SheetRow>,
}

/// 一覧に出すページの選び方
pub enum Which {
    All,
    /// まだ共有へ送っていない
    Unsent,
    /// 保存の新しい順に200枚
    Newest,
}

/// 一覧に出すページ1枚
pub struct Saved {
    pub report_date: String,
    pub shift: String,
    pub page: i64,
    pub saved_at: String,
    pub dirty: bool,
    pub worker: String,
    pub test: bool,
}

impl Head {
    pub fn key(&self) -> PageKey {
        (self.report_date.clone(), self.line.clone(), self.shift.clone(), self.page)
    }
}

/// 共有保存の履歴の列(手元の名前・共有の名前)
pub const HISTORY: [(&str, &str); 14] = [
    ("id", "ID"), ("pressed_at", "押した日時"), ("report_date", "報告日"), ("line", "ライン"), ("shift", "直"), ("pages", "ページ数"), ("worker", "担当者"),
    ("result", "結果"), ("failed_pages", "送れなかったページ数"), ("detail", "理由"), ("pressed_key", "押したときの直"), ("pressed_by", "押した人"), ("via", "通し方"), ("terminal", "端末"),
];

/// 値をそのまま読む(数・字・空の区別を残す)
pub fn raw(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => Value::Int(n),
        ValueRef::Real(v) => Value::Float(v),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Blob(b.to_vec()),
    }
}

fn text(row: &Row, name: &str) -> rusqlite::Result<String> {
    Ok(match row.get_ref(name)? {
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Integer(n) if n != 0 => n.to_string(),
        _ => String::new(),
    })
}

fn number(row: &Row, name: &str) -> rusqlite::Result<f64> {
    Ok(match row.get_ref(name)? {
        ValueRef::Real(v) => v,
        ValueRef::Integer(n) => n as f64,
        _ => 0.0,
    })
}

impl Store {
    /// 日報が作った手元DB を開く。**表は作らない**(形を決めるのは日報の側)
    pub fn open(path: &Path) -> Done<Self> {
        if !path.is_file() {
            return Err(format!("手元のデータベースがありません: {}", path.display()));
        }
        let conn = connection::connect(path, |_| Ok(())).map_err(|e: OpenError| e.to_string())?;
        Ok(Self { conn })
    }

    /// ほかのラインの控えを、メモリに写して開く。古い版の控えも、いまの形に揃える
    pub fn copy(path: &Path) -> Done<Self> {
        copy_of(path).map(|conn| Self { conn }).map_err(|e| e.to_string())
    }

    /// ほかのラインの控えを、読むだけで開く(写さない)
    pub fn look(path: &Path) -> Done<Self> {
        connection::connect_readonly(path, Duration::from_secs(10)).map(|conn| Self { conn }).map_err(|e| e.to_string())
    }

    /// 手元DB そのもの。書くのは `hand.rs` と `month.rs` だけ
    pub(super) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// 期間の、そのラインのページの見出し
    pub fn heads_between(&self, start: Date, end: Date, line: &str) -> Done<HashMap<PageKey, Head>> {
        let rows = self.all("SELECT * FROM daily_header WHERE line=?", [line], |r| {
            Ok(Head {
                report_date: text(r, "report_date")?, line: text(r, "line")?, shift: text(r, "shift")?, page: r.get("page")?, worker: text(r, "worker")?, dirty: number(r, "dirty")? != 0.0,
                // 前の版が作った控えには、印の列が無い
                test: r.as_ref().column_index("test_mark").is_ok_and(|i| r.get::<_, Option<i64>>(i).is_ok_and(|n| n.is_some_and(|n| n != 0))),
            })
        })?;
        Ok(rows.into_iter().filter(|h| Date::parse(&h.report_date).is_some_and(|d| (start..=end).contains(&d))).map(|h| (h.key(), h)).collect())
    }

    /// ロット№の入っている明細の、`columns` の値。(ページ, 行番号, 値)
    pub fn lot_rows<const N: usize>(&self, line: &str, columns: &[&str; N]) -> Done<Vec<(PageKey, i64, [String; N])>> {
        self.all("SELECT * FROM daily_detail WHERE line=? AND TRIM(COALESCE(lot, ''))<>''", [line], |r| {
            let mut cells = [const { String::new() }; N];
            for (cell, name) in cells.iter_mut().zip(columns).filter(|(_, name)| r.as_ref().column_index(name).is_ok()) {
                *cell = text(r, name)?;
            }
            Ok(((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?), r.get("row_no")?, cells))
        })
    }

    /// その直の紙の中身。ページの順
    pub fn sheets(&self, date: &str, line: &str, shift: &str) -> Done<Vec<Sheet>> {
        let given = [date, line, shift];
        let mut rows: HashMap<i64, Vec<SheetRow>> = HashMap::new();
        for (page, row) in self.all("SELECT * FROM daily_detail WHERE report_date=? AND line=? AND shift=? ORDER BY row_no", given, |r| {
            let mut cells = SHEET_CELLS.map(|_| String::new());
            for (cell, name) in cells.iter_mut().zip(SHEET_CELLS).filter(|(_, name)| r.as_ref().column_index(name).is_ok()) {
                *cell = text(r, name)?;
            }
            Ok((r.get("page")?, SheetRow { row_no: r.get("row_no")?, cells }))
        })? {
            rows.entry(page).or_default().push(row);
        }
        self.all("SELECT * FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page", given, |r| {
            let page = r.get("page")?;
            Ok(Sheet {
                report_date: text(r, "report_date")?, line: text(r, "line")?, shift: text(r, "shift")?, page, worker: text(r, "worker")?, day_shift: text(r, "day_shift")?, count: text(r, "count")?, weight_kg: text(r, "weight_kg")?,
                lot_count: text(r, "lot_count")?, coefficient_lot_count: text(r, "coefficient_lot_count")?, reason: text(r, "reason")?, details: rows.remove(&page).unwrap_or_default(),
            })
        })
    }

    /// そのラインのページ(テストの直を除く)
    pub fn entry_keys(&self, line: &str) -> Done<Vec<PageKey>> {
        self.all("SELECT report_date, line, shift, page FROM daily_header WHERE test_mark=0 AND line=?", [line], |r| {
            Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?))
        })
    }

    /// その直のページぜんぶ。明細の欄もぜんぶ
    pub fn entry_pages(&self, (date, line, shift): &Key) -> Done<Vec<checks::Page>> {
        let pages = self.all("SELECT page FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page", [date, line, shift], |r| r.get::<_, i64>("page"))?;
        pages.into_iter().filter_map(|page| self.entry_page(&(date.clone(), line.clone(), shift.clone(), page)).transpose()).collect()
    }

    /// 1ページ。無ければ `None`
    pub fn entry_page(&self, key: &PageKey) -> Done<Option<checks::Page>> {
        let given = params![key.0, key.1, key.2, key.3];
        let head = self.all("SELECT * FROM daily_header WHERE report_date=? AND line=? AND shift=? AND page=?", given, |r| {
            super::hand::HEAD.iter().map(|n| text(r, n)).collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let Some(head) = head.into_iter().next() else { return Ok(None) };
        let rows = self.all("SELECT * FROM daily_detail WHERE report_date=? AND line=? AND shift=? AND page=? ORDER BY row_no", given, |r| {
            let cells = checks::CELLS.iter().map(|n| Ok((n.to_string(), text(r, &n.to_lowercase())?))).collect::<rusqlite::Result<_>>()?;
            Ok(checks::Row { page: key.3, row_no: r.get("row_no")?, cells })
        })?;
        Ok(Some(checks::Page { page: key.3, head, rows }))
    }

    /// 共有へ送るページ。無ければ `None`
    pub fn outgoing(&self, key: &PageKey) -> Done<Option<Outgoing>> {
        let given = params![key.0, key.1, key.2, key.3];
        let rows = self.all("SELECT * FROM daily_detail WHERE report_date=? AND line=? AND shift=? AND page=? ORDER BY row_no", given, |r| {
            let mut cells = OUT_CELLS.map(|_| String::new());
            for (cell, name) in cells.iter_mut().zip(OUT_CELLS) {
                *cell = text(r, name)?;
            }
            Ok((r.get("row_no")?, cells))
        })?;
        let found = self.all("SELECT * FROM daily_header WHERE report_date=? AND line=? AND shift=? AND page=?", given, |r| {
            let mut out = [const { String::new() }; 7];
            for (cell, name) in out.iter_mut().zip(["worker", "day_shift", "count", "weight_kg", "lot_count", "coefficient_lot_count", "reason"]) {
                *cell = text(r, name)?;
            }
            Ok((out, number(r, "test_mark")? != 0.0))
        })?;
        Ok(found.into_iter().next().map(|(head, test)| Outgoing { key: key.clone(), head, test, rows }))
    }

    /// その直の集計(ロットと停止つき)と、作ったときの [稼働, 操業, 稼働率, 生産性]
    pub fn kept_shift(&self, (date, line, shift): &Key) -> Done<Option<(ShiftSummary, [f64; 4])>> {
        let found = self.all("SELECT * FROM packing_report WHERE work_date=? AND line_name=? AND shift=?", [date, line, shift],
                             |r| Ok((r.get::<_, i64>("id")?, report(r)?, [number(r, "operating_time")?, number(r, "operation_time")?, number(r, "operating_rate")?, number(r, "productivity")?])))?;
        found.into_iter().next().map(|(id, mut sum, rest)| {
            sum.lots = self.lots(id)?;
            Ok((sum, rest))
        }).transpose()
    }

    /// その直のページの番号
    pub fn page_numbers(&self, (date, line, shift): &Key) -> Done<Vec<i64>> {
        self.all("SELECT page FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page", [date, line, shift], |r| r.get(0))
    }

    /// 表をそろえて開く。無ければ作る
    pub fn make(path: &Path) -> Result<Self, OpenError> {
        connection::connect(path, ensure_schema).map(|conn| Self { conn })
    }

    /// 直の、ページごとのテストの印
    pub fn test_marks(&self, (date, line, shift): &Key) -> Done<Vec<bool>> {
        self.all("SELECT test_mark FROM daily_header WHERE report_date=? AND line=? AND shift=?", [date, line, shift], |r| Ok(number(r, "test_mark")? != 0.0))
    }

    /// その直を確定(印刷)したか。日は `2026-01-31`
    pub fn closed(&self, day: &str, line: &str, shift: &str) -> Done<bool> {
        Ok(!self.all("SELECT 1 FROM print_status WHERE shift_name=? AND print_date=? AND line=?", [shift, day, line], |_| Ok(()))?.is_empty())
    }

    /// 共有へ出していないページの直(ページの数だけ並ぶ)
    pub fn unsent_shifts(&self) -> Done<Vec<Key>> {
        self.all("SELECT * FROM daily_header WHERE dirty=1", [], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?)))
    }

    /// ページごとの担当者の欄
    pub fn page_workers(&self, (date, line, shift): &Key) -> Done<Vec<String>> {
        self.all("SELECT worker FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page", [date, line, shift], |r| text(r, "worker"))
    }

    /// 引き継いだ人と、その時刻
    pub fn handover_of(&self, (date, line, shift): &Key) -> Done<Option<(String, String)>> {
        let found = self.all("SELECT taken_by, taken_at FROM shift_handover WHERE report_date=? AND line=? AND shift=?", [date, line, shift], |r| Ok((text(r, "taken_by")?, text(r, "taken_at")?)))?;
        Ok(found.into_iter().next())
    }

    /// 「共有へ保存」を押した記録(古い順)
    pub fn pressed(&self, (date, line, shift): &Key) -> Done<Vec<around::Pressed>> {
        self.all("SELECT * FROM push_history WHERE line=? AND report_date=? AND shift=? ORDER BY pressed_at, rowid", [line, date, shift], |r| {
            Ok(around::Pressed { at: text(r, "pressed_at")?, result: text(r, "result")?, by: text(r, "pressed_by")?, worker: text(r, "worker")?, via: text(r, "via")? })
        })
    }

    /// 後日作成の印(開いた時刻・端末・理由)
    pub fn backfill_of(&self, key: &PageKey) -> Done<Option<[String; 3]>> {
        let found = self.all("SELECT opened_at, terminal, note FROM backfill WHERE report_date=? AND line=? AND shift=? AND page=?", params![key.0, key.1, key.2, key.3], |r| {
            Ok([text(r, "opened_at")?, text(r, "terminal")?, text(r, "note")?])
        })?;
        Ok(found.into_iter().next())
    }

    /// その直の担当者(ページの順。重なりは1つに)
    pub fn shift_workers(&self, (date, line, shift): &Key) -> Done<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for name in self.all("SELECT worker FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page", [date, line, shift], |r| text(r, "worker"))? {
            let name = crate::pynum::strip(&name);
            if !name.is_empty() && !out.iter().any(|n| n == name) {
                out.push(name.into());
            }
        }
        Ok(out)
    }

    /// 最近の60ページで2回以上使った停止の記号を、多い順に7つまで
    pub fn frequent_stops(&self, line: &str, known: &BTreeSet<String>) -> Done<Vec<String>> {
        let sql = "SELECT d.s, d.ss, d.sth, d.s4, d.s5 FROM daily_detail d JOIN (SELECT report_date, line, shift, page, saved_at FROM daily_header WHERE line=? ORDER BY saved_at DESC LIMIT 60) h \
                   ON d.report_date=h.report_date AND d.line=h.line AND d.shift=h.shift AND d.page=h.page ORDER BY h.saved_at DESC, d.page, d.row_no";
        let mut st = self.conn.prepare(sql).map_err(why)?;
        let rows = st.query_map([line], |r| (0..5).map(|i| Ok(raw(r.get_ref(i)?).text_or_empty())).collect::<rusqlite::Result<Vec<_>>>()).map_err(why)?;
        let mut used: Vec<(String, usize)> = Vec::new();
        for row in rows {
            for code in row.map_err(why)?.iter().map(|c| strip(c)).filter(|c| known.contains(*c)) {
                match used.iter_mut().find(|u| u.0 == code) {
                    Some(found) => found.1 += 1,
                    None => used.push((code.into(), 1)),
                }
            }
        }
        used.retain(|u| u.1 >= 2);
        used.sort_by_key(|u| std::cmp::Reverse(u.1));
        Ok(used.into_iter().take(7).map(|u| u.0).collect())
    }

    /// 保存の新しい順に200枚。`line` が無ければ、どのラインも
    pub fn saved_keys(&self, line: Option<&str>) -> Done<Vec<serde_json::Value>> {
        let filter = if line.is_some() { " WHERE line=?" } else { "" };
        self.all(&format!("SELECT report_date, line, shift, page, saved_at, dirty FROM daily_header{filter} ORDER BY saved_at DESC LIMIT 200"), rusqlite::params_from_iter(line), |r| {
            Ok(serde_json::json!({"report_date": text(r, "report_date")?, "line": text(r, "line")?, "shift": text(r, "shift")?, "page": r.get::<_, i64>("page")?, "saved_at": r.get::<_, Option<String>>("saved_at")?, "synced": number(r, "dirty")? == 0.0}))
        })
    }

    /// ページぜんぶの (鍵, 作業者, 保存した時刻, 共有へ渡したことがあるか)
    pub fn all_heads(&self) -> Done<Vec<(PageKey, String, String, bool)>> {
        self.all("SELECT report_date, line, shift, page, worker, saved_at, synced_at, synced_hash FROM daily_header", [], |r| {
            let sent = !text(r, "synced_at")?.is_empty() || !text(r, "synced_hash")?.is_empty();
            Ok(((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?), text(r, "worker")?, text(r, "saved_at")?, sent))
        })
    }

    pub fn has_shift(&self, date: &str, line: &str, shift: &str) -> Done<bool> {
        self.conn.query_row("SELECT EXISTS(SELECT 1 FROM daily_header WHERE report_date=? AND line=? AND shift=?)", [date, line, shift], |r| r.get(0)).map_err(why)
    }

    /// そのラインのページ。同じ時刻に保存したページの並びも Python と同じになるように、文は Python と揃える
    pub fn saved_pages(&self, line: &str, which: Which) -> Done<Vec<Saved>> {
        let read = |r: &Row| {
            let test = r.as_ref().column_index("test_mark").is_ok() && number(r, "test_mark")? != 0.0;
            let own = text(r, "line")? == line;
            Ok(own.then_some(Saved { report_date: text(r, "report_date")?, shift: text(r, "shift")?, page: r.get("page")?, saved_at: text(r, "saved_at")?, dirty: number(r, "dirty")? != 0.0, worker: text(r, "worker")?, test }))
        };
        let found = match which {
            Which::All => self.all("SELECT * FROM daily_header WHERE line=?", [line], read),
            Which::Unsent => self.all("SELECT * FROM daily_header WHERE dirty=1", [], read),
            Which::Newest => self.all("SELECT * FROM daily_header WHERE line=? ORDER BY saved_at DESC LIMIT 200", [line], read),
        };
        Ok(found?.into_iter().flatten().collect())
    }

    /// 手元の時間用の行
    pub fn shift_rows(&self) -> Done<Vec<ShiftRow>> {
        self.all("SELECT shift_key, start_time, end_time, target_lines, early_min, overtime_min FROM shift_config ORDER BY rowid", [], |r| {
            let row = ShiftRow::new(&text(r, "shift_key")?, &text(r, "start_time")?, &text(r, "end_time")?, &text(r, "target_lines")?);
            Ok(ShiftRow { early: number(r, "early_min")? as i64, overtime: number(r, "overtime_min")? as i64, ..row })
        })
    }

    /// 押した記録(古い順)
    pub fn push_history(&self) -> Done<Vec<[Value; 14]>> {
        self.history("")
    }

    /// まだ共有へ写していない記録(古い順)
    pub fn unshared_history(&self) -> Done<Vec<[Value; 14]>> {
        self.history(" WHERE shared=0")
    }

    fn history(&self, filter: &str) -> Done<Vec<[Value; 14]>> {
        self.all(&format!("SELECT * FROM push_history{filter} ORDER BY pressed_at, rowid"), [], |r| {
            let mut out = [const { Value::Null }; 14];
            for (cell, (name, _)) in out.iter_mut().zip(HISTORY) {
                *cell = raw(r.get_ref(name)?);
            }
            Ok(out)
        })
    }

    /// 日報のある月(テストの直は除く)
    pub fn month_keys(&self) -> Done<Vec<Month>> {
        let rows = self.all("SELECT DISTINCT report_date FROM daily_header WHERE test_mark=0", [], |r| text(r, "report_date"))?;
        let found: BTreeSet<Month> = rows.iter().filter_map(|t| Date::parse(t)).map(Month::of).collect();
        Ok(found.into_iter().collect())
    }

    /// 月ごとの、中身の指紋
    fn month_fingerprints(&self) -> Done<BTreeMap<Month, String>> {
        let mut pages: BTreeMap<Month, Vec<String>> = BTreeMap::new();
        let rows = self.all("SELECT report_date, line, shift, page, content_hash FROM daily_header WHERE test_mark=0", [], |r| {
            let date = text(r, "report_date")?;
            let item = [date.clone(), text(r, "line")?, text(r, "shift")?, r.get::<_, i64>("page")?.to_string(), text(r, "content_hash")?].join("\t");
            Ok((date, item))
        })?;
        for (date, item) in rows {
            if let Some(date) = Date::parse(&date) {
                pages.entry(Month::of(date)).or_default().push(item);
            }
        }
        Ok(pages.into_iter().map(|(month, mut items)| {
            items.sort();
            let digest = Sha1::digest(items.join("\n").as_bytes());
            (month, digest.iter().map(|b| format!("{b:02x}")).collect())
        }).collect())
    }

    /// 書き出しを済ませ、そのあと中身が変わっていない月
    pub fn settled_months(&self) -> Done<BTreeSet<Month>> {
        let rows = self.all("SELECT year, month, fingerprint FROM month_rollover", [], |r| {
            Ok((Month { year: r.get("year")?, month: r.get("month")? }, text(r, "fingerprint")?))
        })?;
        if rows.is_empty() {
            return Ok(BTreeSet::new());
        }
        let now = self.month_fingerprints()?;
        Ok(rows.into_iter().filter(|(month, print)| now.get(month) == Some(print)).map(|(month, _)| month).collect())
    }

    pub fn mark_rolled(&self, month: Month, now: NaiveDateTime) -> Done<()> {
        let print = self.month_fingerprints()?.remove(&month).unwrap_or_default();
        self.conn.execute(
            "INSERT INTO month_rollover (year, month, done_at, fingerprint) VALUES (?, ?, ?, ?) \
             ON CONFLICT(year, month) DO UPDATE SET done_at=excluded.done_at, fingerprint=excluded.fingerprint",
            params![month.year, month.month, now.format("%Y-%m-%dT%H:%M:%S").to_string(), print],
        ).map_err(why)?;
        Ok(())
    }

    /// その月のページ(テストの直は除く)
    pub fn month_pages(&self, month: Month) -> Done<Vec<Page>> {
        let rows = self.all("SELECT report_date, line, shift, page, dirty FROM daily_header WHERE test_mark=0", [], |r| {
            Ok(Page { line: text(r, "line")?, report_date: text(r, "report_date")?, shift: text(r, "shift")?, page: r.get("page")?, dirty: r.get::<_, i64>("dirty")? != 0 })
        })?;
        Ok(rows.into_iter().filter(|p| Date::parse(&p.report_date).is_some_and(|d| Month::of(d) == month)).collect())
    }

    /// その月に、まだ共有へ送っていないページがあるか
    pub fn month_has_pending(&self, month: Month) -> Done<bool> {
        Ok(self.month_pages(month)?.iter().any(|p| p.dirty))
    }

    /// 残してある集計を、日付 → 直 の順に。明細も付ける
    pub fn kept_between(&self, start: Date, end: Date, line: &str) -> Done<Vec<Kept>> {
        let mut found: Vec<(i64, Kept)> = self.all("SELECT * FROM packing_report WHERE line_name=? ORDER BY work_date", [line], |r| {
            let sum = report(r)?;
            let Some(date) = Date::parse(&sum.report_date) else { return Ok(None) };
            Ok(Some((r.get::<_, i64>("id")?, Kept { date, sum, operating: number(r, "operating_time")?, operation: number(r, "operation_time")?, rate: number(r, "operating_rate")?, productivity: number(r, "productivity")? })))
        })?.into_iter().flatten().filter(|(_, k)| (start..=end).contains(&k.date)).collect();
        found.sort_by(|(_, a), (_, b)| (a.date, shift_key(&a.sum.shift)).cmp(&(b.date, shift_key(&b.sum.shift))));
        found.into_iter().map(|(id, mut one)| {
            one.sum.lots = self.lots(id)?;
            Ok(one)
        }).collect()
    }

    pub fn reports_between(&self, start: Date, end: Date, line: &str) -> Done<Vec<(Date, ShiftSummary)>> {
        Ok(self.kept_between(start, end, line)?.into_iter().map(|k| (k.date, k.sum)).collect())
    }

    /// まだ共有へ送っていないページの数。`line` が無ければ全部のライン
    pub fn pending(&self, line: Option<&str>) -> Done<i64> {
        self.conn.query_row("SELECT COUNT(*) FROM daily_header WHERE dirty=1 AND (?1 IS NULL OR line=?1)", [line], |r| r.get(0)).map_err(why)
    }

    /// 日報のある直(テストの直は除く)
    pub fn saved_shifts(&self, start: Date, end: Date, line: &str) -> Done<Vec<(Date, Key)>> {
        let rows = self.all("SELECT DISTINCT report_date, line, shift FROM daily_header WHERE test_mark=0 AND line=?", [line],
                            |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?)))?;
        Ok(rows.into_iter().filter_map(|k| Some((Date::parse(&k.0)?, k))).filter(|(d, _)| (start..=end).contains(d)).collect())
    }

    /// 日報のある直(どのラインも。テストの直は除く)
    pub fn all_saved_shifts(&self, start: Date, end: Date) -> Done<Vec<(Date, Key)>> {
        let rows = self.all("SELECT DISTINCT report_date, line, shift FROM daily_header WHERE test_mark=0", [], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?)))?;
        Ok(rows.into_iter().filter_map(|k| Some((Date::parse(&k.0)?, k))).filter(|(d, _)| (start..=end).contains(d)).collect())
    }

    /// 渡された直のうち、集計が無いか、前の版の分け方で作ってあるもの
    pub fn lacking_shifts(&self, keys: Vec<Key>) -> Done<Vec<Key>> {
        let have: BTreeSet<Key> = self.all("SELECT work_date, line_name, shift FROM packing_report", [], |r| Ok((text(r, "work_date")?, text(r, "line_name")?, text(r, "shift")?)))?.into_iter().collect();
        let mut stale: HashMap<String, BTreeSet<Key>> = HashMap::new();
        let mut out = Vec::new();
        for key in keys {
            if !stale.contains_key(&key.1) {
                stale.insert(key.1.clone(), self.stale_shifts(&key.1)?);
            }
            if !have.contains(&key) || stale[&key.1].contains(&key) {
                out.push(key);
            }
        }
        Ok(out)
    }

    /// テストの直
    pub fn test_shifts(&self) -> Done<Vec<Key>> {
        self.all("SELECT DISTINCT report_date, line, shift FROM daily_header WHERE test_mark<>0", [], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?)))
    }

    /// そのラインのページぜんぶ(テストの直も)
    pub fn page_keys(&self, line: &str) -> Done<Vec<PageKey>> {
        self.all("SELECT report_date, line, shift, page FROM daily_header WHERE line=?", [line], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?)))
    }

    /// 直の、ページごとの指紋(いまの中身・控えとそろえた中身)
    pub fn page_prints(&self, (date, line, shift): &Key) -> Done<Vec<(i64, String, String)>> {
        self.all("SELECT page, content_hash, base_hash FROM daily_header WHERE report_date=? AND line=? AND shift=?", [date, line, shift], |r| Ok((r.get("page")?, text(r, "content_hash")?, text(r, "base_hash")?)))
    }

    /// 共有へ送っていないページ
    pub fn unsent_pages(&self) -> Done<Vec<PageKey>> {
        self.all("SELECT * FROM daily_header WHERE dirty=1", [], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?)))
    }

    /// 共有へ送っていない直の集計
    pub fn unsent_reports(&self) -> Done<Vec<Key>> {
        self.all("SELECT * FROM packing_report WHERE dirty=1", [], |r| Ok((text(r, "work_date")?, text(r, "line_name")?, text(r, "shift")?)))
    }

    /// 標準作業時間へ写すのを待っている直
    pub fn time_waiting(&self) -> Done<Vec<Key>> {
        self.all("SELECT work_date, line, shift FROM standard_time_pending ORDER BY queued_at, rowid", [], |r| Ok((text(r, "work_date")?, text(r, "line")?, text(r, "shift")?)))
    }

    /// 控えへ写すのを待っているページ
    pub fn backup_waiting(&self) -> Done<Vec<PageKey>> {
        self.all("SELECT report_date, line, shift, page FROM backup_pending ORDER BY queued_at, rowid", [], |r| Ok((text(r, "report_date")?, text(r, "line")?, text(r, "shift")?, r.get("page")?)))
    }

    /// 集計CSV を書けていない日(作業日・ライン・いつ・わけ)
    pub fn owed(&self) -> Done<Vec<[String; 4]>> {
        self.conn.execute_batch(super::hand::OWED).map_err(why)?;
        self.all("SELECT report_date, line, at, error FROM csv_owed ORDER BY at", [], |r| Ok([text(r, "report_date")?, text(r, "line")?, text(r, "at")?, text(r, "error")?]))
    }

    /// 内訳番号99 を「その他停止」に分ける前に作った集計
    pub fn stale_shifts(&self, line: &str) -> Done<BTreeSet<Key>> {
        let rows = self.all("SELECT DISTINCT r.work_date, r.line_name, r.shift FROM packing_stop_detail s JOIN packing_report_detail d ON s.detail_id=d.id JOIN packing_report r ON d.report_id=r.id \
                             WHERE r.line_name=? AND s.stop_kind='管理ロス停止' AND TRIM(s.stop_code) IN ('99', '９９')", [line],
                            |r| Ok((text(r, "work_date")?, text(r, "line_name")?, text(r, "shift")?)))?;
        Ok(rows.into_iter().collect())
    }

    /// その直のページ。テストの直なら `None`
    pub fn shift_pages(&self, key: &Key) -> Done<Option<Vec<sheet::Page>>> {
        let pages = self.pages("report_date=? AND line=? AND shift=?", [&key.0, &key.1, &key.2])?;
        Ok((!pages.iter().any(|(_, test)| *test)).then(|| pages.into_iter().map(|(p, _)| p).collect()))
    }

    /// そのラインの、`end` までのページ(テストの直は除く)。日付 → 直 → ページ の順
    pub fn pages_until(&self, end: Date, line: &str) -> Done<Vec<(Date, sheet::Page)>> {
        let mut found: Vec<(Date, sheet::Page)> = self.pages("line=?", [line])?.into_iter()
            .filter_map(|(p, test)| Some((Date::parse(&p.report_date).filter(|_| !test)?, p))).filter(|(d, _)| *d <= end).collect();
        found.sort_by(|(a, p), (b, q)| (a, &p.shift, p.page).cmp(&(b, &q.shift, q.page)));
        Ok(found)
    }

    fn pages<const N: usize>(&self, filter: &str, given: [&str; N]) -> Done<Vec<(sheet::Page, bool)>> {
        let mut details: HashMap<(String, String, u32), Vec<Detail>> = HashMap::new();
        let names: Vec<&str> = Detail::default().fields().iter().map(|(name, _)| *name).collect();
        let rows = self.all(&format!("SELECT * FROM daily_detail WHERE {filter} ORDER BY row_no"), rusqlite::params_from_iter(given), |r| {
            let mut one = Detail { row_no: number(r, "row_no")? as u32, ..Detail::default() };
            for name in &names {
                one.set(name, &text(r, name)?);
            }
            Ok(((text(r, "report_date")?, text(r, "shift")?, number(r, "page")? as u32), one))
        })?;
        for (key, one) in rows {
            details.entry(key).or_default().push(one);
        }
        self.all(&format!("SELECT * FROM daily_header WHERE {filter} ORDER BY report_date, shift, page"), rusqlite::params_from_iter(given), |r| {
            let mut page = sheet::Page {
                report_date: text(r, "report_date")?, line: text(r, "line")?, shift: text(r, "shift")?, page: number(r, "page")? as u32,
                worker: text(r, "worker")?, day_shift: text(r, "day_shift")?, reason: text(r, "reason")?, details: Vec::new(),
            };
            page.details = details.remove(&(page.report_date.clone(), page.shift.clone(), page.page)).unwrap_or_default();
            Ok((page, number(r, "test_mark")? != 0.0))
        })
    }

    fn lots(&self, report: i64) -> Done<Vec<Lot>> {
        let mut stops: HashMap<i64, Vec<Stop>> = HashMap::new();
        let rows = self.all("SELECT s.* FROM packing_stop_detail s JOIN packing_report_detail d ON d.id=s.detail_id WHERE d.report_id=? ORDER BY s.detail_id, s.stop_no", [report],
                            |r| Ok((r.get::<_, i64>("detail_id")?, stop(r)?)))?;
        for (id, one) in rows {
            stops.entry(id).or_default().push(one);
        }
        self.all("SELECT * FROM packing_report_detail WHERE report_id=? ORDER BY page, row_no", [report], |r| {
            let mut lot = lot(r)?;
            lot.stops = stops.remove(&r.get::<_, i64>("id")?).unwrap_or_default();
            Ok(lot)
        })
    }

    fn all<T>(&self, sql: &str, params: impl rusqlite::Params, mut read: impl FnMut(&Row) -> rusqlite::Result<T>) -> Done<Vec<T>> {
        let mut st = self.conn.prepare(sql).map_err(why)?;
        let rows = st.query_map(params, |r| read(r)).map_err(why)?.collect::<rusqlite::Result<_>>();
        rows.map_err(why)
    }
}

fn report(r: &Row) -> rusqlite::Result<ShiftSummary> {
    Ok(ShiftSummary {
        report_date: text(r, "work_date")?,
        line: text(r, "line_name")?,
        shift: text(r, "shift")?,
        pages: number(r, "pages")? as usize,
        worker: text(r, "worker_name")?,
        day_shift: text(r, "daytime_operation")?,
        reason: text(r, "reason")?,
        quantity: number(r, "total_quantity")?,
        weight_kg: number(r, "total_weight")?,
        work_minutes: number(r, "work_time")?,
        management_loss: number(r, "equipment_stop_total")?,
        sudden_stop: number(r, "setup_stop_total")?,
        handling_stop: number(r, "handling_stop_total")?,
        other_stop: number(r, "other_stop_total")?,
        lot_count: number(r, "total_lot_count")? as usize,
        coefficient_lot_count: number(r, "coefficient_lot_count")?,
        lots: Vec::new(),
    })
}

fn lot(r: &Row) -> rusqlite::Result<Lot> {
    let clock = |name| r.get::<_, Option<i64>>(name);
    Ok(Lot {
        page: match number(r, "page")? as u32 { 0 => 1, n => n },
        row_no: number(r, "row_no")? as u32,
        lot_no: text(r, "lot_no")?,
        material_condition: text(r, "material_condition")?,
        dimension: text(r, "dimension")?,
        incoming_quantity: number(r, "incoming_quantity")?,
        start_hour: clock("start_hour")?,
        start_minute: clock("start_minute")?,
        end_hour: clock("end_hour")?,
        end_minute: clock("end_minute")?,
        worker_count: number(r, "worker_count")?,
        interleaf: text(r, "interleaf")?,
        packing_quantity: number(r, "packing_quantity")?,
        packing_package_count: number(r, "packing_package_count")?,
        vc_type: text(r, "vc_type")?,
        etc: text(r, "etc")?,
        actual_quantity: number(r, "actual_quantity")?,
        actual_weight: number(r, "actual_weight")?,
        work_time: number(r, "work_time")?,
        unit_weight: number(r, "unit_weight")?,
        coefficient_lot_count: number(r, "coefficient_lot_count")?,
        purpose_code: text(r, "purpose_code")?,
        purpose_name: text(r, "purpose_name")?,
        delivery_destination: text(r, "delivery_destination")?,
        packing_spec_no: text(r, "packing_spec_no")?,
        coil_vertical_split: text(r, "coil_vertical_split")?,
        coil_horizontal_split: text(r, "coil_horizontal_split")?,
        hiki_no: text(r, "hiki_no")?,
        stops: Vec::new(),
    })
}

fn stop(r: &Row) -> rusqlite::Result<Stop> {
    Ok(Stop {
        no: number(r, "stop_no")? as u32,
        code: text(r, "stop_code")?,
        reason: text(r, "stop_reason")?,
        // 分類は、溜めたときの名前のまま。記号から分け直さない
        kind: Kind::from_name(&text(r, "stop_kind")?).unwrap_or(Kind::Uncounted),
        minutes: number(r, "stop_minutes")?,
        break_range: text(r, "break_range")?,
    })
}
