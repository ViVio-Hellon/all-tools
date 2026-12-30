//! 日報の自動計算: 単重・枚数・重量・直の合計(土1。元: `tools/nippou/nippou/logic/calculations.py`)

use std::collections::HashMap;

use crate::numeric::{format_fixed, is_numeric_str, to_float_str};
use crate::pynum::{strip, Num};

/// 1画面ぶんの欄。**並びは入れた順**(合計は、この順に足す)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows(pub Vec<(i64, HashMap<String, String>)>);

impl Rows {
    pub fn row(&self, number: i64) -> Option<&HashMap<String, String>> {
        self.0.iter().find(|(n, _)| *n == number).map(|(_, r)| r)
    }

    fn row_mut(&mut self, number: i64) -> &mut HashMap<String, String> {
        let at = self.0.iter().position(|(n, _)| *n == number).unwrap_or_else(|| {
            self.0.push((number, HashMap::new()));
            self.0.len() - 1
        });
        &mut self.0[at].1
    }

    fn cell(&self, number: i64, name: &str) -> &str {
        self.row(number).map_or("", |r| cell(r, name))
    }
}

fn cell<'a>(row: &'a HashMap<String, String>, name: &str) -> &'a str {
    row.get(name).map_or("", String::as_str)
}

/// 数でなければ 0(VBA の `val()`)
fn or_zero(text: &str) -> Num<f64> {
    if is_numeric_str(text) { to_float_str(text) } else { Ok(0.0) }
}

/// 単重 = 重量 ÷ 枚数
pub fn unit_weight(con: &str, wei: &str, uni: &str, lot: &str) -> Num<String> {
    if !(is_numeric_str(con) && is_numeric_str(wei)) {
        return Ok(String::new());
    }
    let count = to_float_str(con)?;
    if count != 0.0 && uni.is_empty() && !lot.is_empty() {
        return format_fixed(to_float_str(wei)? / count, 2);
    }
    Ok(String::new())
}

/// 包み数 = 枚数 ÷ 包数(いまは使っていない。移した記録として残す)
pub fn package_count(mai: &str, tut: &str) -> Num<String> {
    if !(is_numeric_str(mai) && is_numeric_str(tut)) {
        return Ok(String::new());
    }
    let (mai, tut) = (to_float_str(mai)?, to_float_str(tut)?);
    if mai != 0.0 && tut != 0.0 { format_fixed(mai / tut, 0) } else { Ok(String::new()) }
}

/// 実績合計 枚数 = 個装単位 枚数 × 梱包単位 包数
pub fn package_total(mai: &str, tut: &str) -> Num<String> {
    let total = or_zero(mai)? * or_zero(tut)?;
    if total == 0.0 { Ok(String::new()) } else { format_fixed(total, 0) }
}

/// その行から上へさかのぼって、いちばん近い単重。無ければ 0
pub fn previous_unit_weight(rows: &Rows, row: i64) -> Num<f64> {
    for number in (1..=row).rev() {
        let text = strip(rows.cell(number, "UNI"));
        if is_numeric_str(text) {
            return to_float_str(text);
        }
    }
    Ok(0.0)
}

/// 実績合計 重量 = 枚数 × 単重。**すでに重量が入っていれば触らない**
pub fn work_weight(con: &str, unit: f64, mai: &str, tut: &str, wei: &str) -> Num<String> {
    let current = strip(wei);
    if !current.is_empty() && current != "0.0" {
        return Ok(current.into());
    }
    if unit <= 0.0 || strip(mai).is_empty() || strip(tut).is_empty() {
        return Ok(String::new());
    }
    format_fixed(or_zero(con)? * unit, 1)
}

/// 直の合計(枚数, 重量)
pub fn totals(rows: &Rows) -> Num<(String, String)> {
    let (mut count, mut weight) = (0.0, 0.0);
    for (_, row) in &rows.0 {
        count += or_zero(strip(cell(row, "CON")))?;
        weight += or_zero(strip(cell(row, "WEI")))?;
    }
    let show = |v: f64, digits| if v == 0.0 { Ok(String::new()) } else { format_fixed(v, digits) };
    Ok((show(count, 0)?, show(weight, 1)?))
}

/// Kg をトンにした添え書き
pub fn tons(weight_kg: &str) -> Num<String> {
    let text = strip(weight_kg);
    if !is_numeric_str(text) {
        return Ok(String::new());
    }
    let value = to_float_str(text)? / 1000.0;
    if value == 0.0 { Ok(String::new()) } else { format_fixed(value, 2) }
}

/// 重量の元になる欄。この2つを変えたときだけ「重量を変更しますか」と聞く
pub const WEIGHT_SOURCES: [&str; 2] = ["MAI", "TUT"];

/// その行の重量を、いま入っている値を無視して計算し直すといくつか
pub fn weight_if_recalculated(rows: &Rows, row: i64) -> Num<String> {
    let (mai, tut) = (rows.cell(row, "MAI"), rows.cell(row, "TUT"));
    work_weight(&package_total(mai, tut)?, previous_unit_weight(rows, row)?, mai, tut, "")
}

/// 「重量を変更しますか」と聞くなら新しい値。聞かなくてよければ空
pub fn weight_needs_asking(rows: &Rows, row: i64, changed: &str) -> Num<String> {
    let current = strip(rows.cell(row, "WEI"));
    if !WEIGHT_SOURCES.contains(&changed) || current.is_empty() || current == "0.0" {
        return Ok(String::new());
    }
    let fresh = weight_if_recalculated(rows, row)?;
    Ok(if fresh == current { String::new() } else { fresh })
}

/// 1画面ぶんの重量計算。先に枚数を全部決めてから、単重をさかのぼる
pub fn apply_weights(rows: &mut Rows, row_count: i64) -> Num<(String, String)> {
    for number in 1..=row_count {
        let con = package_total(rows.cell(number, "MAI"), rows.cell(number, "TUT"))?;
        rows.row_mut(number).insert("CON".into(), con);
    }
    for number in 1..=row_count {
        let wei = work_weight(rows.cell(number, "CON"), previous_unit_weight(rows, number)?, rows.cell(number, "MAI"),
                              rows.cell(number, "TUT"), rows.cell(number, "WEI"))?;
        rows.row_mut(number).insert("WEI".into(), wei);
    }
    totals(rows)
}
