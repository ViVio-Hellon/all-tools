//! `--csv-day`: 日報が**残してある集計**から、日ごとの集計CSV 3本と説明2つを作って返す。
//!
//! 正式な集計CSV の中身はここが作る(日報 4.56.0)。日報の `reporting/csv_rust.py` が呼び、返ったバイト列を
//! そのまま置く。`--csv-check` は明細から計算し直して比べるもの、こちらは**画面とグラフが読むのと同じ集計**を
//! CSV の形にするもの(集計したあとで明細が変わっていても、画面と CSV が食い違わない)。
//!
//! ```text
//! 標準入力  {"date": "2026年8月26日", "line": "HVC",
//!            "shifts": [{"shift": "1直", "worker": "", "day_shift": "", "reason": "", "totals": ["数", …7つ],
//!                        "lots": [{"page": 1, "row_no": 1, "texts": ["字", …13], "numbers": ["数", …9],
//!                                  "clocks": [7, 0, null, null],
//!                                  "stops": [[1, "記号", "名前", "分類", "分", "休憩の時刻"]]}]}]}
//! 標準出力  {"core": "0.2.0", "aggregate": "…", "detail": "…", "stop": "…", "legend": "…", "guide": "…"}
//! ```
//!
//! 数は Python の `repr` の字で受け取る(JSON の数にすると、最後の桁が変わることがある)。並びは渡された順。
//! できなかったときは `{"error": "…"}` と終了コード 1。**理由に中身の値は書かない。**

use nippou_core::csv;
use nippou_core::date::Date;
use nippou_core::day::{DaySummary, Lot, ShiftSummary, Stop};
use nippou_core::stops::Kind;
use serde_json::{json, Value};

use crate::csv_check::{answer, number, text};

type Made<T> = Result<T, &'static str>;

pub fn run() -> i32 {
    answer(make)
}

fn make(raw: &[u8]) -> Made<Value> {
    let given: Value = serde_json::from_slice(raw).map_err(|_| "渡された形を読めません")?;
    let (date_text, line) = (text(&given["date"])?, text(&given["line"])?);
    let date = Date::parse(&date_text).ok_or("作業日を読めません")?;
    let shifts = list(&given["shifts"])?.iter().map(|one| shift_of(one, &date_text, &line)).collect::<Made<_>>()?;
    let day = DaySummary { date, line, shifts, excluded_pages: 0 };
    let body = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|_| "作った CSV が文字になりません");
    Ok(json!({
        "core": nippou_core::VERSION,
        "aggregate": body(csv::aggregate(&day))?,
        "detail": body(csv::detail(&day))?,
        "stop": body(csv::stops(&day))?,
        "legend": body(csv::legend(date))?,
        "guide": body(csv::guide())?,
    }))
}

fn list(value: &Value) -> Made<&Vec<Value>> {
    value.as_array().ok_or("並びがありません")
}

fn many<const N: usize, T>(value: &Value, one: impl Fn(&Value) -> Made<T>) -> Made<[T; N]> {
    let found = list(value)?.iter().map(one).collect::<Made<Vec<T>>>()?;
    found.try_into().map_err(|_| "欄の数が違います")
}

fn float(value: &Value) -> Made<f64> {
    text(value)?.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or("数の欄を読めません")
}

fn clock(value: &Value) -> Made<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    value.as_i64().map(Some).ok_or("時・分の欄を読めません")
}

fn shift_of(one: &Value, date: &str, line: &str) -> Made<ShiftSummary> {
    let [quantity, weight_kg, work_minutes, management_loss, sudden_stop, handling_stop, other_stop] =
        many(&one["totals"], float)?;
    Ok(ShiftSummary {
        report_date: date.to_string(),
        line: line.to_string(),
        shift: text(&one["shift"])?,
        worker: text(&one["worker"])?,
        day_shift: text(&one["day_shift"])?,
        reason: text(&one["reason"])?,
        quantity,
        weight_kg,
        work_minutes,
        management_loss,
        sudden_stop,
        handling_stop,
        other_stop,
        lots: list(&one["lots"])?.iter().map(lot_of).collect::<Made<_>>()?,
        ..ShiftSummary::default()
    })
}

fn lot_of(one: &Value) -> Made<Lot> {
    let [lot_no, material_condition, dimension, interleaf, vc_type, etc, purpose_code, purpose_name, delivery_destination, packing_spec_no, coil_vertical_split, coil_horizontal_split, hiki_no] =
        many(&one["texts"], text)?;
    let [incoming_quantity, worker_count, packing_quantity, packing_package_count, actual_quantity, actual_weight, work_time, unit_weight, coefficient_lot_count] =
        many(&one["numbers"], float)?;
    let [start_hour, start_minute, end_hour, end_minute] = many(&one["clocks"], clock)?;
    Ok(Lot {
        page: number(&one["page"])?,
        row_no: number(&one["row_no"])?,
        lot_no,
        material_condition,
        dimension,
        incoming_quantity,
        start_hour,
        start_minute,
        end_hour,
        end_minute,
        worker_count,
        interleaf,
        packing_quantity,
        packing_package_count,
        vc_type,
        etc,
        actual_quantity,
        actual_weight,
        work_time,
        unit_weight,
        coefficient_lot_count,
        purpose_code,
        purpose_name,
        delivery_destination,
        packing_spec_no,
        coil_vertical_split,
        coil_horizontal_split,
        hiki_no,
        stops: list(&one["stops"])?.iter().map(stop_of).collect::<Made<_>>()?,
    })
}

fn stop_of(one: &Value) -> Made<Stop> {
    Ok(Stop {
        no: number(&one[0])?,
        code: text(&one[1])?,
        reason: text(&one[2])?,
        kind: Kind::from_name(&text(&one[3])?).ok_or("知らない停止の分類です")?,
        minutes: float(&one[4])?,
        break_range: text(&one[5])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given() -> Value {
        json!({"date": "2026年8月26日", "line": "HVC", "shifts": [{
            "shift": "1直", "worker": "人", "day_shift": "有", "reason": "",
            "totals": ["5.0", "1000.0", "60.0", "0.0", "30.0", "0.0", "0.0"],
            "lots": [{"page": 1, "row_no": 2,
                "texts": ["A1", "", "", "", "", "", "", "", "", "", "", "", ""],
                "numbers": ["0.0", "0.0", "0.0", "0.0", "5.0", "1000.0", "60.0", "0.1", "0.0"],
                "clocks": [0, 5, null, null],
                "stops": [[2, "タ", "名前", "突発停止", "30.0", ""]]}]}]})
    }

    #[test]
    fn 残した集計をそのまま形にする() {
        let made = make(given().to_string().as_bytes()).unwrap();
        let of = |name: &str| made[name].as_str().unwrap().to_string();
        for name in ["aggregate", "detail", "stop", "legend", "guide"] {
            assert!(of(name).starts_with('\u{feff}'), "{name}");
        }
        assert!(of("aggregate").contains("2026年8月26日,HVC,1直,5,1.00,60,1410,1440,0,30,0,0,30,97.9,0.04\r\n"));
        assert!(of("detail").contains(",A1,,,,00,05,,,"));
        assert!(of("stop").contains(",直の合計,段取り・突発停止,タ,名前,"));
        assert!(of("legend").contains("2026年8月"));
    }

    #[test]
    fn 形が違えば中身を書かずに断る() {
        let places = [
            ("/date", json!("8/26")),
            ("/shifts/0/totals", json!(["1.0"])),
            ("/shifts/0/totals/0", json!("nan")),
            ("/shifts/0/lots/0/texts/0", json!(5)),
            ("/shifts/0/lots/0/clocks/0", json!("ひみつ")),
            ("/shifts/0/lots/0/stops/0/3", json!("ひみつ")),
        ];
        for (path, value) in places {
            let mut bad = given();
            *bad.pointer_mut(path).unwrap() = value;
            let why = make(bad.to_string().as_bytes()).unwrap_err();
            assert!(!why.contains("ひみつ"), "{path}");
        }
    }
}
