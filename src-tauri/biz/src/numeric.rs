//! 日報の数の読み方と四捨五入(土1。元: `tools/nippou/nippou/logic/numeric.py`)

use crate::pynum::{py_float, strip, trunc, Num, NumError, Value};

/// VBA の `IsNumeric`。空は数ではない。前後の空白・符号・全角の数字は読む
pub fn is_numeric(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(_) | Value::Int(_) | Value::Float(_) => true,
        other => is_numeric_str(&other.py_str()),
    }
}

pub fn is_numeric_str(text: &str) -> bool {
    py_float(strip(text)).is_some()
}

/// `float(str(value).strip())`。読めなければ断る
pub fn to_float(value: &Value) -> Num<f64> {
    to_float_str(&value.py_str())
}

pub fn to_float_str(text: &str) -> Num<f64> {
    py_float(strip(text)).ok_or(NumError("数ではありません"))
}

/// VBA の `Format`。半分は 0 から遠い方へ(Python の `round` は偶数の側なので使わない)
pub fn vba_round_half_away_from_zero(value: f64, ndigits: i32) -> Num<f64> {
    let factor = 10f64.powi(ndigits);
    let scaled = value * factor;
    let whole = if scaled >= 0.0 { (scaled + 0.5).floor() } else { (scaled - 0.5).ceil() };
    Ok(trunc(whole)? / factor)
}

/// `Format(value, "0")` / `Format(value, "0.00")`
pub fn format_fixed(value: f64, ndigits: usize) -> Num<String> {
    Ok(format!("{:.ndigits$}", vba_round_half_away_from_zero(value, ndigits as i32)?))
}
