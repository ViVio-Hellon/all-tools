//! 共有の日報データを、画面のために読む(元: `services/shared_reports.py`)
//!
//! **読むだけ。** 決めた秒数で読み終わらなければあきらめる(共有が重い日に、画面を待たせない)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use rusqlite::{Connection, Row};

use super::lots::{day_of, tidy_lot, Hit, Wanted};
use super::store::{raw, Head, PageKey};
use crate::connection::{connect_readonly, OpenError};
use crate::line_names;
use crate::pynum::{format_g, py_float, strip, Value};
use crate::pyos::file_name;
use crate::pystr::nfkc;
use crate::source_db::{quote_identifier, SUFFIXES};
use crate::log;

const NAME: &str = "nippou.services.shared_reports";
const PAGES: [&str; 2] = ["頁", "ページ"];

#[derive(Clone, Copy, PartialEq)]
pub enum Status {
    Ok,
    Access,
    Missing,
    Unreachable,
    Timeout,
    Error,
}

impl Status {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Access => "access",
            Self::Missing => "missing",
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }
}

/// 共有の置き場所と、表の名前
#[derive(Clone)]
pub struct Shared {
    pub place: PathBuf,
    /// 画面に出す場所
    pub shown: String,
    pub header: String,
    pub detail: String,
    pub seconds: f64,
    /// 当たった行が、これを超えたら読むのをやめる
    pub cap: usize,
}

pub struct Readout {
    pub status: Status,
    pub rows: Vec<Hit>,
    pub truncated: bool,
    /// 読めなかったわけ
    pub detail: String,
}

impl Readout {
    fn of(status: Status, detail: String) -> Self {
        Self { status, rows: Vec::new(), truncated: false, detail }
    }
}

/// 道の拡張子が sqlite3 のものか(違えば Access)
pub fn is_sqlite(path: &Path) -> bool {
    path.extension().is_some_and(|e| SUFFIXES.iter().any(|s| e.eq_ignore_ascii_case(&s[1..])))
}

/// 共有の表の名前に使えない字を替える
pub fn table_name(template: &str, line: &str) -> String {
    let safe: String = strip(line).chars().map(|c| match c {
        '[' => '(',
        ']' => ')',
        '.' | '!' | '`' => '_',
        c => c,
    }).collect();
    template.replace("{line}", if safe.is_empty() { "Unknown" } else { &safe })
}

/// 共有の値を字へ。`1.0` は `1`
pub fn as_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => i32::from(*b).to_string(),
        Value::Float(f) if f.is_finite() && f.fract() == 0.0 => format!("{f:.0}"),
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        v => v.py_str(),
    }
}

/// ページ・行番号。整数として読めなければ `None`
fn whole(v: &Value) -> Option<i64> {
    let of = |f: f64| (f.is_finite() && f.fract() == 0.0).then_some(f as i64);
    match v {
        Value::Null => None,
        Value::Int(n) => Some(*n),
        Value::Float(f) => of(*f),
        v => of(py_float(strip(&nfkc(&v.py_str())))?),
    }
}

/// 表の列の並び
struct Columns(Vec<String>);

impl Columns {
    fn of(conn: &Connection, table: &str) -> rusqlite::Result<Self> {
        let mut st = conn.prepare(&format!("PRAGMA table_info({})", quote_identifier(table)))?;
        let names = st.query_map([], |r| r.get(1))?.collect::<rusqlite::Result<_>>();
        names.map(Self)
    }
    fn get(&self, row: &Row, name: &str) -> rusqlite::Result<Option<Value>> {
        self.0.iter().position(|c| c == name).map(|i| row.get_ref(i).map(raw)).transpose()
    }
    fn text(&self, row: &Row, name: &str) -> rusqlite::Result<String> {
        Ok(self.get(row, name)?.map_or_else(String::new, |v| as_text(&v)))
    }
    /// 無ければ読めない列
    fn must(&self, row: &Row, name: &str) -> Result<Value, OpenError> {
        self.get(row, name)?.ok_or_else(|| OpenError::Refused("No item with that key".into()))
    }
    fn has_page(&self) -> bool {
        self.0.iter().any(|c| PAGES.contains(&c.as_str()))
    }
    /// 頁の列は、前の版では「ページ」だった。両方あれば、入っているほう
    fn page(&self, row: &Row) -> rusqlite::Result<Option<i64>> {
        for name in self.0.iter().filter(|c| PAGES.contains(&c.as_str())) {
            match self.get(row, name)? {
                None | Some(Value::Null) => {}
                Some(v) => return Ok(whole(&v)),
            }
        }
        Ok(None)
    }
}

impl Shared {
    pub fn reason(&self, status: Status) -> String {
        let name = file_name(self.shown.as_ref());
        match status {
            Status::Ok => String::new(),
            Status::Access => format!("共有の日報データ({name})が Access なので"),
            Status::Missing => format!("共有の日報データ({name})がまだ無いので"),
            Status::Unreachable => format!("共有の日報データの置き場所({})に届かないので", Path::new(&self.shown).parent().unwrap_or(Path::new("")).display()),
            Status::Timeout => format!("共有の日報データを読むのに {}秒を超えたので", format_g(self.seconds, 6)),
            Status::Error => format!("共有の日報データ({name})を読めなかったので"),
        }
    }

    /// 探しているロットの行。`lines` の順に読む
    pub fn lot_rows(&self, lines: &[String], wanted: &Wanted) -> Readout {
        if !is_sqlite(Path::new(&self.shown)) {
            return Readout::of(Status::Access, String::new());
        }
        let limit = Duration::from_secs_f64(self.seconds.max(0.0));
        let deadline = Instant::now() + limit;
        let (tell, told) = mpsc::channel();
        let (own, lines, wanted) = (self.clone(), lines.to_vec(), wanted.clone());
        // 届かない共有は、開くだけで何十秒も戻らないことがある。別のスレッドに任せて、先に答える
        let started = std::thread::Builder::new().name("shared-reports".into()).spawn(move || {
            let _ = tell.send(own.read(&lines, &wanted, deadline));
        });
        let found = match started {
            Err(e) => Err(OpenError::Refused(e.to_string())),
            Ok(_) => match told.recv_timeout(limit + Duration::from_millis(500)) {
                Ok(found) => found,
                Err(_) => return self.late(),
            },
        };
        match found {
            Ok(found) => found,
            Err(e) if e.to_string().to_lowercase().contains("interrupted") => self.late(),
            Err(e) => {
                log::warn(NAME, &format!("共有の日報データを読めませんでした {}: {e}", self.shown));
                Readout::of(Status::Error, e.to_string())
            }
        }
    }

    fn late(&self) -> Readout {
        log::warn(NAME, &format!("共有の日報データを {}秒で読み終われませんでした: {}", format_g(self.seconds, 6), self.shown));
        Readout::of(Status::Timeout, String::new())
    }

    fn read(&self, lines: &[String], wanted: &Wanted, deadline: Instant) -> Result<Readout, OpenError> {
        if !self.place.is_file() {
            let reachable = self.place.parent().is_some_and(Path::is_dir);
            return Ok(Readout::of(if reachable { Status::Missing } else { Status::Unreachable }, String::new()));
        }
        let conn = connect_readonly(&self.place, deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(500)))?;
        conn.progress_handler(2000, Some(move || Instant::now() > deadline));
        let tables: HashSet<String> = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut out = Readout::of(Status::Ok, String::new());
        for line in lines {
            let mut taken: HashSet<PageKey> = HashSet::new();
            let old = line_names::by_official(line).filter(|d| d.official != d.old).map(|d| d.old);
            for name in [Some(line.as_str()), old].into_iter().flatten() {
                let (header, detail) = (table_name(&self.header, name), table_name(&self.detail, name));
                if !tables.contains(&header) || !tables.contains(&detail) {
                    continue;
                }
                let mut heads = self.heads(&conn, &header, line, wanted)?;
                heads.retain(|key, _| !taken.contains(key));
                if heads.is_empty() {
                    continue;
                }
                self.hits(&conn, &detail, &heads, wanted, &mut out.rows)?;
                taken.extend(heads.into_keys());
                if out.rows.len() > self.cap {
                    out.truncated = true;
                    out.rows.truncate(self.cap);
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    fn heads(&self, conn: &Connection, table: &str, line: &str, wanted: &Wanted) -> Result<HashMap<PageKey, Head>, OpenError> {
        let have = Columns::of(conn, table)?;
        let mut st = conn.prepare(&format!("SELECT * FROM {}", quote_identifier(table)))?;
        let mut rows = st.query([])?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next()? {
            let report_date = have.text(r, "報告日")?;
            if !wanted.in_span(&report_date) {
                continue;
            }
            let page = if have.has_page() { have.page(r)? } else { Some(1) };
            let own = line_names::upgrade(&have.text(r, "ライン")?);
            let Some(page) = page.filter(|_| own == line) else { continue };
            let one = Head { report_date, line: own, shift: have.text(r, "直")?, page, worker: have.text(r, "担当者")?, dirty: false, test: strip(&have.text(r, "テスト")?) == "1" };
            out.insert(one.key(), one);
        }
        Ok(out)
    }

    fn hits(&self, conn: &Connection, table: &str, heads: &HashMap<PageKey, Head>, wanted: &Wanted, out: &mut Vec<Hit>) -> Result<(), OpenError> {
        let have = Columns::of(conn, table)?;
        let mut st = conn.prepare(&format!("SELECT * FROM {}", quote_identifier(table)))?;
        let mut rows = st.query([])?;
        let mut left = (self.cap + 1).saturating_sub(out.len());
        while let Some(r) = rows.next()? {
            let date = have.text(r, "報告日")?;
            if left == 0 {
                break;
            }
            // 列が無ければ、列の名前そのものを字として比べていた(SQLite の決まり)
            let lot = have.get(r, "LOT")?.map_or_else(|| "LOT".into(), |v| as_text(&v));
            if !wanted.in_span(&date) || !tidy_lot(&lot).starts_with(&wanted.lot) {
                continue;
            }
            left -= 1;
            let (line, shift) = (line_names::upgrade(&as_text(&have.must(r, "ライン")?)), as_text(&have.must(r, "直")?));
            let Some(page) = have.page(r)? else { continue };
            let Some(head) = heads.get(&(date, line, shift, page)) else { continue };
            let Some(row_no) = whole(&have.must(r, "行番号")?) else { continue };
            let mut cells = super::lots::DETAIL.map(|_| String::new());
            for (cell, (_, name)) in cells.iter_mut().zip(super::lots::DETAIL) {
                *cell = have.text(r, name)?;
            }
            out.push(Hit { head: head.clone(), row_no, cells, source: "共有", local: false });
        }
        Ok(())
    }
}

/// 日付の範囲に入っているか
impl Wanted {
    pub fn in_span(&self, text: &str) -> bool {
        day_of(text).is_some_and(|d: NaiveDate| (self.start..=self.end).contains(&d))
    }
}
