//! `--csv-check`: 日報1日ぶんの明細から、集計CSV 3本を `nippou-core` で作って返す。
//!
//! 日報(Python)が自分の CSV を書いたあと、裏で呼んで1バイトずつ比べる(`tools/nippou` の
//! `services/csv_check.py`)。**比べるのは日報の側で、ここは作るだけ**。ファイルも共有も読み書きしない。
//!
//! ```text
//! 標準入力  {"date": "2026年8月26日", "line": "HVC", "stops": {"1直": {"0": "休憩食事"}},
//!            "pages": [{"shift": "1直", "page": 1, "worker": "", "day_shift": "", "reason": "",
//!                       "details": [{"row_no": 1, "lot": "…", …}]}]}
//! 標準出力  {"core": "0.2.0", "aggregate": "…", "detail": "…", "stop": "…"}   (BOM・CRLF も中身のまま)
//! ```
//!
//! 除く人のページは、日報が外してから渡す(名前や決まりはここへ来ない)。できなかったときは
//! `{"error": "…"}` と終了コード 1。**理由に中身の値は書かない。**

use std::io::{Read, Write};

use nippou_core::csv;
use nippou_core::day::{Day, Options};
use nippou_core::sheet::{Detail, Page};
use serde_json::{json, Value};

pub fn run() -> i32 {
    answer(make)
}

/// 標準入力を渡して答えを標準出力へ返す。できなければ理由と 1
pub(crate) fn answer(make: fn(&[u8]) -> Result<Value, &'static str>) -> i32 {
    let mut raw = Vec::new();
    let answer = match std::io::stdin().lock().read_to_end(&mut raw) {
        Ok(_) => make(&raw),
        Err(_) => Err("標準入力を読めません"),
    };
    let (body, code) = match answer {
        Ok(body) => (body, 0),
        Err(why) => (json!({ "error": why }), 1),
    };
    let mut out = std::io::stdout().lock();
    match out.write_all(body.to_string().as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

fn make(raw: &[u8]) -> Result<Value, &'static str> {
    let given: Value = serde_json::from_slice(raw).map_err(|_| "渡された形を読めません")?;
    let (date, line) = (text(&given["date"])?, text(&given["line"])?);
    let mut day = Day::new(&date, &line).ok_or("作業日を読めません")?;
    for page in given["pages"].as_array().ok_or("ページがありません")? {
        if !day.put(page_of(page, &date, &line)?) {
            return Err("ページの作業日が違います");
        }
    }
    let mut options = Options::default();
    for (shift, names) in given["stops"].as_object().into_iter().flatten() {
        let names = names.as_object().ok_or("停止の名前の形が違います")?;
        let labels = names.iter().map(|(code, name)| Ok::<_, &'static str>((code.clone(), text(name)?)));
        options.stops_of.insert(shift.clone(), labels.collect::<Result<_, _>>()?);
    }
    let made = day.summarize(&options);
    let body = |bytes: Vec<u8>| String::from_utf8(bytes).map_err(|_| "作った CSV が文字になりません");
    Ok(json!({
        "core": nippou_core::VERSION,
        "aggregate": body(csv::aggregate(&made))?,
        "detail": body(csv::detail(&made))?,
        "stop": body(csv::stops(&made))?,
    }))
}

pub(crate) fn text(value: &Value) -> Result<String, &'static str> {
    value.as_str().map(String::from).ok_or("字の欄に字が入っていません")
}

pub(crate) fn number(value: &Value) -> Result<u32, &'static str> {
    value.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("ページか行の番号が違います")
}

fn page_of(page: &Value, date: &str, line: &str) -> Result<Page, &'static str> {
    let mut details = Vec::new();
    for row in page["details"].as_array().ok_or("明細がありません")? {
        let mut detail = Detail { row_no: number(&row["row_no"])?, ..Detail::default() };
        for (name, value) in row.as_object().ok_or("明細の形が違います")? {
            if name != "row_no" && !detail.set(name, &text(value)?) {
                return Err("部品が知らない欄があります");
            }
        }
        details.push(detail);
    }
    Ok(Page {
        report_date: date.to_string(),
        line: line.to_string(),
        shift: text(&page["shift"])?,
        page: number(&page["page"])?,
        worker: text(&page["worker"])?,
        day_shift: text(&page["day_shift"])?,
        reason: text(&page["reason"])?,
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given() -> Value {
        json!({"date": "2026年8月26日", "line": "HVC", "stops": {"1直": {"0": "休憩食事"}},
               "pages": [{"shift": "1直", "page": 1, "worker": "人", "day_shift": "有", "reason": "",
                          "details": [{"row_no": 1, "lot": "A1", "con": "5", "s": "0", "th": "30"}]}]})
    }

    #[test]
    fn 三本を作って返す() {
        let made = make(given().to_string().as_bytes()).unwrap();
        assert_eq!(made["core"], nippou_core::VERSION);
        for name in ["aggregate", "detail", "stop"] {
            let body = made[name].as_str().unwrap();
            assert!(body.starts_with('\u{feff}') && body.ends_with("\r\n"), "{name}");
        }
        assert!(made["stop"].as_str().unwrap().contains(",0,休憩食事,"));
        let mut empty = given();
        empty["pages"] = json!([]);
        assert_eq!(make(empty.to_string().as_bytes()).unwrap()["stop"].as_str().unwrap().lines().count(), 1);
    }

    #[test]
    fn 形が違えば理由だけを返し中身は書かない() {
        for (path, value) in [("/pages/0/details/0/lot", json!(5)), ("/pages/0/page", json!("x")), ("/date", json!("8/26"))] {
            let mut bad = given();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(make(bad.to_string().as_bytes()).is_err(), "{path}");
        }
        let mut unknown = given();
        unknown["pages"][0]["details"][0]["新しい欄"] = json!("ひみつ");
        let why = make(unknown.to_string().as_bytes()).unwrap_err();
        assert!(!why.contains("ひみつ") && !why.contains("新しい欄"));
    }
}
