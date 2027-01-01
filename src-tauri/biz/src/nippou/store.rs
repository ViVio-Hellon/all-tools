//! 日報の手元DB を読む(元: `db/repository.py` の、月の書き出しと集計が使うところ)

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use chrono::NaiveDateTime;
use nippou_core::csv::Month;
use nippou_core::date::Date;
use nippou_core::day::{Lot, ShiftSummary, Stop};
use nippou_core::stops::Kind;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, Row};
use sha1::{Digest, Sha1};

use crate::connection::{self, OpenError};
use crate::sqlite_toolkit::error_text;

/// 失敗のわけ(Python の `str(exc)` と同じ文)
pub type Done<T> = Result<T, String>;

const SHIFTS: [&str; 4] = ["1直", "2直", "3直", "日勤"];

/// 直の並び。知らない直は、あとに名前の順
pub fn shift_key(shift: &str) -> (usize, &str) {
    (SHIFTS.iter().position(|s| *s == shift).unwrap_or(99), shift)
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

pub struct Store {
    conn: Connection,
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
    pub fn reports_between(&self, start: Date, end: Date, line: &str) -> Done<Vec<(Date, ShiftSummary)>> {
        let mut found: Vec<(Date, i64, ShiftSummary)> = self.all("SELECT * FROM packing_report WHERE line_name=?", [line], |r| Ok((r.get::<_, i64>("id")?, report(r)?)))?
            .into_iter().filter_map(|(id, one)| Some((Date::parse(&one.report_date)?, id, one))).filter(|(date, ..)| (start..=end).contains(date)).collect();
        found.sort_by(|a, b| (a.0, shift_key(&a.2.shift)).cmp(&(b.0, shift_key(&b.2.shift))));
        found.into_iter().map(|(date, id, mut one)| {
            one.lots = self.lots(id)?;
            Ok((date, one))
        }).collect()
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
