//! 集計の画面の表(元: `presenters/agg_admin.py`)

use chrono::NaiveDateTime;
use nippou_core::date::Date;
use nippou_core::day::Lot;
use serde_json::{json, Value as J};

use super::summary::{by_key, points, rows, stop_text, Reading, Row, Seen};
use super::store::Kept;
use crate::line_names::label;
use crate::numeric::format_fixed;
use crate::pynum::{format_g, Num};

/// 表1つ
#[derive(Default)]
pub struct Table {
    pub key: &'static str,
    pub title: String,
    pub note: String,
    pub columns: Vec<String>,
    pub numeric: Vec<bool>,
    pub rows: Vec<Vec<String>>,
    pub empty: String,
    /// 行ごとの印(行と同じ並び。空なら印なし)
    pub row_marks: Vec<&'static str>,
}

impl Table {
    pub fn json(&self) -> J {
        json!({"key": self.key, "title": self.title, "note": self.note, "columns": self.columns, "numeric": self.numeric, "rows": self.rows,
               "empty": self.empty, "count": self.rows.len(), "row_marks": self.row_marks})
    }
}

/// 見出しの並び
pub fn named(columns: &[&str]) -> Vec<String> {
    columns.iter().map(|c| c.to_string()).collect()
}

const NO_ROWS: &str = "この期間に保存された行はありません";
/// (見出し, 数の列か)
const LOT_COLUMNS: [(&str, bool); 28] = [
    ("作業日", false), ("直", false), ("ページ", false), ("行", false), ("ロット№", false), ("材・調質", false), ("厚×幅×丈", false), ("検入枚数", true), ("開始", false), ("終了", false),
    ("作業人数", true), ("合紙", false), ("個装枚数", true), ("梱包包数", true), ("ＶＣ種別", false), ("反転・EX etc", false), ("実績枚数", true), ("実績重量", true), ("作業(分)", true), ("単重", true),
    ("係数ﾛｯﾄ数", true), ("用途コード", false), ("用途名", false), ("納入先", false), ("包装仕様NO", false), ("コイル縦割", false), ("コイル横縦割", false), ("作業停止", false),
];

fn clock(hour: Option<i64>, minute: Option<i64>) -> String {
    if hour.is_none() && minute.is_none() { String::new() } else { format!("{}:{:02}", hour.unwrap_or(0), minute.unwrap_or(0)) }
}

fn lot_row(r: &Row) -> Num<Vec<String>> {
    let l: &Lot = r.lot;
    let n = format_fixed;
    let stops = l.stops.iter().map(|s| Ok(format!("{} {}分", stop_text(&s.code, &s.reason), n(s.minutes, 0)?))).collect::<Num<Vec<_>>>()?.join(" / ");
    Ok(vec![
        r.shift.sum.report_date.clone(), r.shift.sum.shift.clone(), l.page.to_string(), l.row_no.to_string(), l.lot_no.clone(), l.material_condition.clone(), l.dimension.clone(), n(l.incoming_quantity, 0)?,
        clock(l.start_hour, l.start_minute), clock(l.end_hour, l.end_minute), n(l.worker_count, 0)?, l.interleaf.clone(), n(l.packing_quantity, 0)?, n(l.packing_package_count, 0)?, l.vc_type.clone(), l.etc.clone(),
        n(l.actual_quantity, 0)?, n(l.actual_weight, 1)?, n(l.work_time, 0)?, n(l.unit_weight, 3)?, n(l.coefficient_lot_count, 2)?, l.purpose_code.clone(), l.purpose_name.clone(), l.delivery_destination.clone(),
        l.packing_spec_no.clone(), l.coil_vertical_split.clone(), l.coil_horizontal_split.clone(), stops,
    ])
}

fn lot_table(shifts: &[Kept], note: &str) -> Num<Table> {
    Ok(Table {
        key: "lots", title: "ロット一覧".into(), note: note.into(), columns: LOT_COLUMNS.iter().map(|c| c.0.to_string()).collect(), numeric: LOT_COLUMNS.iter().map(|c| c.1).collect(),
        rows: rows(shifts).iter().map(lot_row).collect::<Num<_>>()?, empty: NO_ROWS.into(), row_marks: vec![],
    })
}

fn key_table(shifts: &[Kept], start: Date, end: Date, note: &str) -> Num<Table> {
    let n = format_fixed;
    let wide = rows(shifts);
    let found = by_key(&wide).iter().filter(|g| (start..=end).contains(&g.last.shift.date)).map(|g| {
        let names: Vec<&str> = g.shifts.iter().map(|s| s.split_once(' ').map_or(s.as_str(), |(_, t)| t)).collect();
        let stops: Vec<String> = g.stops.iter().map(|s| format!("{} {}分×{}", s.text(), format_g(s.minutes, 6), s.times)).collect();
        let mut row = vec![g.last.shift.sum.report_date.clone(), names.join("→") + if g.shifts.len() > 1 { "(またぎ)" } else { "" }];
        row.extend(g.key.iter().map(|k| k.to_string()));
        row.extend([n(g.packages, 0)?, n(g.quantity, 0)?, n(g.weight_kg / 1000.0, 3)?, n(g.work, 0)?, n(g.stop_minutes(), 0)?, stops.join(" / ")]);
        Ok(row)
    }).collect::<Num<_>>()?;
    Ok(Table {
        key: "by_key", title: "ロット・用途・納入先ごと".into(), note: note.into(),
        columns: named(&["作業日", "直", "ロット№", "用途コード", "用途名", "納入先", "包装仕様NO", "梱包数(包)", "枚数", "重量(t)", "作業(分)", "停止(分)", "停止の内訳"]),
        numeric: (0..13).map(|i| (7..12).contains(&i)).collect(), rows: found, empty: NO_ROWS.into(), row_marks: vec![],
    })
}

fn shift_table(shifts: &[Kept], note: &str) -> Num<Table> {
    let n = format_fixed;
    let found = shifts.iter().map(|k| {
        let s = &k.sum;
        Ok(vec![
            s.report_date.clone(), s.shift.clone(), s.worker.clone(), if s.day_shift.is_empty() { "無".into() } else { s.day_shift.clone() }, s.pages.to_string(), s.lot_count.to_string(), n(s.coefficient_lot_count, 2)?,
            n(s.quantity, 0)?, n(s.weight_ton(), 3)?, n(s.work_minutes, 0)?, n(s.management_loss, 0)?, n(s.sudden_stop, 0)?, n(s.handling_stop, 0)?, n(s.other_stop, 0)?,
            n(k.operating, 0)?, n(k.operation, 0)?, n(k.rate, 1)?, n(k.productivity, 2)?,
        ])
    }).collect::<Num<_>>()?;
    Ok(Table {
        key: "shifts", title: "直別の集計".into(), note: note.into(),
        columns: named(&["作業日", "直", "作業者", "昼稼働", "ページ", "ﾛｯﾄ数", "係数ﾛｯﾄ数", "枚数", "重量(t)", "作業(分)", "管理ロス", "突発", "ﾊﾝﾄﾞﾘﾝｸﾞ", "その他", "稼働(分)", "操業(分)", "稼働率(%)", "生産性(t/h)"]),
        numeric: (0..18).map(|i| i >= 4).collect(), rows: found, empty: "この期間に保存された直はありません".into(), row_marks: vec![],
    })
}

fn day_table(shifts: &[Kept], note: &str) -> Num<Table> {
    let n = format_fixed;
    let found = points(shifts).iter().map(|p| {
        Ok(vec![p.sum.report_date.clone(), p.shifts.to_string(), n(p.sum.weight_ton(), 3)?, n(p.sum.quantity, 0)?, n(p.stop, 0)?, n(p.operating, 0)?, n(p.productivity(), 2)?, n(p.rate(), 1)?, n(p.cumulative, 0)?])
    }).collect::<Num<_>>()?;
    Ok(Table {
        key: "days", title: "日別の集計".into(), note: note.into(), columns: named(&["作業日", "直数", "直重量(t)", "直枚数(枚)", "停止(分)", "稼働時間(分)", "生産性(t/h)", "稼働率(%)", "累積枚数(枚)"]),
        numeric: (0..9).map(|i| i >= 1).collect(), rows: found, empty: "この期間に保存された日はありません".into(), row_marks: vec![],
    })
}

pub fn view(read: &Reading, start: Date, end: Date, now: NaiveDateTime) -> Seen<J> {
    let wide = read.shifts(Reading::look_back(start), end)?;
    let shifts: Vec<Kept> = wide.iter().filter(|k| k.date >= start).cloned().collect();
    let note = format!("{} 〜 {} / {}", start.iso(), end.iso(), label(&read.line, ""));
    let tables = || Ok([day_table(&shifts, &note)?, shift_table(&shifts, &note)?, key_table(&wide, start, end, &note)?, lot_table(&shifts, &note)?]);
    let tables: [Table; 4] = tables().map_err(|e: crate::pynum::NumError| e.0.to_string())?;
    Ok(json!({"line": read.line, "start": start.iso(), "end": end.iso(), "tables": tables.iter().map(Table::json).collect::<Vec<_>>(), "generated_at": now.format("%H:%M").to_string()}))
}
