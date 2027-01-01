//! 数字の出し方(画面の「式」。元: `logic/formula.py`)

use nippou_core::day::ShiftSummary;
use serde_json::{json, Value as J};

use crate::numeric::format_fixed;
use crate::pynum::{round, sum, Num};

const DAY: f64 = 1440.0;
const DAY_TEXT: &str = "定数(1日)";

fn n(value: f64, digits: usize) -> Num<String> {
    format_fixed(value, digits)
}

/// 式に入れた数1つ。整数(直の数など)は、整数のまま渡す
fn term(label: &str, value: f64, whole: bool, unit: &str, digits: usize, source: &str) -> Num<J> {
    let shown = if whole { json!(value as i64) } else { json!(round(value, 4)) };
    Ok(json!({"label": label, "value": shown, "unit": unit, "text": format!("{}{unit}", n(value, digits)?), "source": source}))
}

fn step(key: &str, name: &str, formula: &str, substituted: String, result: String, terms: Vec<J>, note: &str) -> J {
    json!({"key": key, "name": name, "formula": formula, "substituted": substituted, "result": result, "terms": terms, "note": note,
           "lines": [format!("{name} = {formula}"), format!("= {substituted}"), format!("= {result}")]})
}

fn or_none(text: String) -> String {
    if text.is_empty() { "(なし)".into() } else { text }
}

/// 直を合わせた数
pub struct Totals {
    pub shifts: usize,
    pub stopped: f64,
    pub whole: f64,
    pub weight_ton: f64,
    pub operating: f64,
    pub hours: f64,
    pub rate: f64,
    pub productivity: f64,
}

pub fn totals(rows: &[ShiftSummary]) -> Totals {
    let (stopped, whole) = (sum(rows.iter().map(ShiftSummary::stop_total)), (1440 * rows.len()) as f64);
    let (weight_ton, operating) = (sum(rows.iter().map(|r| r.weight_kg)) / 1000.0, whole - stopped);
    let hours = operating / 60.0;
    Totals {
        shifts: rows.len(), stopped, whole, weight_ton, operating, hours,
        rate: if whole > 0.0 { (operating / whole * 100.0).max(0.0) } else { 0.0 },
        productivity: if hours > 0.0 { weight_ton / hours } else { 0.0 },
    }
}

impl Totals {
    fn whole_term(&self, label: &str) -> Num<J> {
        term(label, self.whole, false, "分", 0, "計算")
    }
    /// 直が1つも無ければ、足す物が無い(整数の 0)
    fn stop_term(&self) -> Num<J> {
        term("停止合計", self.stopped, self.shifts == 0, "分", 0, "計算")
    }
    fn whole_terms(&self) -> Num<Vec<J>> {
        Ok(vec![term("1440", DAY, true, "分", 0, DAY_TEXT)?, term("直数", self.shifts as f64, true, "直", 0, "計算")?])
    }
    fn productivity_text(&self) -> Num<String> {
        Ok(if self.hours > 0.0 {
            format!("{w} ÷ ({} ÷ 60) = {w} ÷ {}", n(self.operating, 0)?, n(self.hours, 2)?, w = n(self.weight_ton, 2)?)
        } else {
            "稼働時間が0なので割れません".into()
        })
    }
    fn productivity_terms(&self) -> Num<Vec<J>> {
        Ok(vec![term("重量(t)", self.weight_ton, false, "t", 2, "計算")?, term("稼働時間(h)", self.hours, false, "h", 2, "計算")?])
    }
}

/// その日ぜんぶ
pub fn day_steps(rows: &[ShiftSummary], cumulative: f64, period_note: &str) -> Num<Vec<J>> {
    let t = totals(rows);
    let no_shift = || "直がありません".to_string();
    let mut out = vec![
        step("day_shifts", "直数", "保存のあった直を数える", or_none(rows.iter().map(|r| r.shift.as_str()).collect::<Vec<_>>().join(" + ")), format!("{} 直", t.shifts),
             rows.iter().map(|r| term(&r.shift, 1.0, true, "直", 0, "保存済み")).collect::<Num<_>>()?, ""),
        step("day_whole", "のべ時間(分)", "1440分 × 直数", format!("1440 × {}", t.shifts), format!("{} 分", n(t.whole, 0)?), t.whole_terms()?, "直の平均にしないために、直の数だけ伸ばします"),
        step("day_stop", "停止合計(分)", "直ごとの停止を足す",
             or_none(rows.iter().map(|r| Ok(format!("{} {}", r.shift, n(r.stop_total(), 0)?))).collect::<Num<Vec<_>>>()?.join(" + ")), format!("{} 分", n(t.stopped, 0)?),
             rows.iter().map(|r| term(&r.shift, r.stop_total(), false, "分", 0, "計算")).collect::<Num<_>>()?, ""),
        step("day_operating", "稼働時間(分)", "のべ時間 − 停止合計", format!("{} − {}", n(t.whole, 0)?, n(t.stopped, 0)?), format!("{} 分", n(t.operating, 0)?), vec![t.whole_term("のべ時間")?, t.stop_term()?], ""),
        step("day_rate", "稼働率(%)", "(のべ時間 − 停止合計) ÷ のべ時間 × 100",
             if t.whole > 0.0 { format!("({w} − {}) ÷ {w} × 100", n(t.stopped, 0)?, w = n(t.whole, 0)?) } else { no_shift() }, format!("{} %", n(t.rate, 1)?),
             vec![t.whole_term("のべ時間")?, t.stop_term()?], "直ごとの稼働率の平均ではありません。平均にすると、1直だけ動いた日と3直とも動いた日が同じ数字になります"),
        step("day_productivity", "生産性(t/h)", "重量(t) ÷ 稼働時間(h)", t.productivity_text()?, format!("{} t/h", n(t.productivity, 2)?), t.productivity_terms()?, ""),
    ];
    if cumulative != 0.0 {
        let text = if period_note.is_empty() { "期間内の日別枚数の積み上げ" } else { period_note };
        out.push(step("day_cumulative", "累積枚数(枚)", "期間の初日から、その日までの枚数を足す", text.into(), format!("{} 枚", n(cumulative, 0)?), vec![term("累積", cumulative, false, "枚", 0, "計算")?],
                      "1日の数ではありません。期間は画面の開始日〜終了日(既定は月初〜当日)で、VBAの集計シートも同じ範囲でした"));
    }
    Ok(out)
}

/// 期間ぜんぶ
pub fn period_steps(rows: &[ShiftSummary], note: &str) -> Num<Vec<J>> {
    let t = totals(rows);
    let days = rows.iter().map(|r| r.report_date.as_str()).filter(|d| !d.is_empty()).collect::<std::collections::HashSet<_>>().len();
    let place = if note.is_empty() { "期間" } else { note };
    Ok(vec![
        step("period_shifts", "直数(期間)", "期間に保存のあった直を数える", format!("{place} に {days}日ぶん"), format!("{} 直", t.shifts),
             vec![term("日数", days as f64, true, "日", 0, "保存済み")?, term("直数", t.shifts as f64, true, "直", 0, "保存済み")?],
             "日数ではなく直数で数えます ── 2直しか動かなかった日を3直ぶんで割ると、稼働率が実際より低く出ます"),
        step("period_whole", "予定総時間(分)", "1440分 × 直数", format!("1440 × {}", t.shifts), format!("{} 分", n(t.whole, 0)?), t.whole_terms()?, ""),
        step("period_stop", "停止合計(分)", "期間の停止をぜんぶ足す", format!("{place} の {}直ぶん", t.shifts), format!("{} 分", n(t.stopped, 0)?), vec![t.stop_term()?], ""),
        step("period_operating", "稼働時間(分)", "予定総時間 − 停止合計", format!("{} − {}", n(t.whole, 0)?, n(t.stopped, 0)?), format!("{} 分", n(t.operating, 0)?), vec![t.whole_term("予定総時間")?, t.stop_term()?], ""),
        step("period_rate", "稼働率(%)", "稼働時間 ÷ 予定総時間 × 100",
             if t.whole > 0.0 { format!("{} ÷ {} × 100", n(t.operating, 0)?, n(t.whole, 0)?) } else { "直がありません".into() }, format!("{} %", n(t.rate, 1)?),
             vec![term("稼働時間", t.operating, false, "分", 0, "計算")?, t.whole_term("予定総時間")?], "日ごとの稼働率の平均ではありません。平均にすると、1直だけ動いた日と3直とも動いた日が同じ重さになります"),
        step("period_productivity", "生産性(t/h)", "期間合計重量(t) ÷ 稼働時間(h)", t.productivity_text()?, format!("{} t/h", n(t.productivity, 2)?), t.productivity_terms()?, ""),
    ])
}
