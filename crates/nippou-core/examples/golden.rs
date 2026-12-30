//! 部品を動かして、`golden/python_side.py` と同じ形のファイルを書く(比べるための道具)
//!
//! ```text
//! cargo run --example golden -- --cases golden/cases --out <フォルダ>
//! cargo run --release --example golden -- --books <フォルダ> --out <フォルダ> [--line ..]
//! ```
//!
//! 実物のブックは読むだけです。画面には冊数だけを出し、中身は出しません。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use nippou_core::day::{names_of, Day, DaySummary, Exclude, Lot, Options, Stop};
use nippou_core::stops::{self, Category, Origin, Picked, Reason, ReasonCsv, Reasons};
use nippou_core::{csv, lines, sheet, xlsx};
use serde_json::{json, Value};

type Fail = Box<dyn std::error::Error>;

fn main() {
    if let Err(reason) = run() {
        eprintln!("{reason}");
        std::process::exit(2);
    }
}

#[derive(Default)]
struct Args {
    cases: Option<PathBuf>,
    books: Option<PathBuf>,
    out: Option<PathBuf>,
    line: String,
    stop_csv: Option<PathBuf>,
    stop_master: Option<PathBuf>,
}

/// 部品へ渡すもの(`golden/cases/*/input/option.json` と同じ中身)
#[derive(Default)]
struct Given {
    line: String,
    starts: sheet::ShiftStarts,
    csv: ReasonCsv,
    master: Reasons,
    /// 除く人は名前で書かず、「この直の作業者」で指す
    exclude_worker_of: Vec<String>,
    exclude_team_of: Vec<String>,
    /// ブックに出てこなくても書き出す月とライン
    months: Vec<(csv::Month, String)>,
}

fn args() -> Result<Args, Fail> {
    let mut found = Args::default();
    let mut rest = std::env::args_os().skip(1);
    while let Some(name) = rest.next() {
        let name = name.to_string_lossy().into_owned();
        let value = rest
            .next()
            .ok_or_else(|| format!("{name} の値がありません"))?;
        match name.as_str() {
            "--cases" => found.cases = Some(value.into()),
            "--books" => found.books = Some(value.into()),
            "--out" => found.out = Some(value.into()),
            "--line" => found.line = value.to_string_lossy().into_owned(),
            "--stop-csv" => found.stop_csv = Some(value.into()),
            "--stop-master" => found.stop_master = Some(value.into()),
            _ => return Err(format!("知らない指定です: {name}").into()),
        }
    }
    Ok(found)
}

fn run() -> Result<(), Fail> {
    let args = args()?;
    let out = real(args.out.as_deref().ok_or("--out を指してください")?)?;
    if out.exists() && out.read_dir()?.next().is_some() {
        return Err("出力先が空ではありません。空のフォルダを指してください".into());
    }
    match (&args.cases, &args.books) {
        (Some(cases), None) => {
            let mut folders: Vec<PathBuf> = cases
                .read_dir()?
                .map(|e| e.map(|e| e.path()))
                .collect::<Result<_, _>>()?;
            folders.sort();
            for folder in folders {
                let input = folder.join("input");
                let option: Value =
                    serde_json::from_slice(&std::fs::read(input.join("option.json"))?)?;
                let books = strings(&option["books"])
                    .iter()
                    .map(|n| (n.clone(), input.join(n)))
                    .collect();
                one(
                    books,
                    &given_of(&option, &input)?,
                    &out.join(folder.file_name().unwrap_or_default()),
                )?;
            }
        }
        (None, Some(books)) => {
            let books = books.canonicalize()?;
            // 作業者名・納入先が入るので、リポジトリの中には置かせない
            let repo = real(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
            if books.starts_with(&repo) || out.starts_with(&repo) {
                return Err(
                    "実物のブックと、そこから作るものは、リポジトリの中に置けません".into(),
                );
            }
            if books.starts_with(&out) || out.starts_with(&books) {
                return Err("出力先は、ブックのフォルダと別にしてください".into());
            }
            let mut found = Vec::new();
            walk(&books, &books, &mut found)?;
            if found.is_empty() {
                return Err("ブックが1冊もありません".into());
            }
            let count = found.len();
            let mut given = Given {
                line: args.line,
                ..Given::default()
            };
            if let Some(path) = args.stop_csv {
                given.csv = stop_csv(&path)?;
            }
            if let Some(path) = args.stop_master {
                // Python 側が書いた 4_stops.json。表から来た分類の行だけを借りる(表は sqlite なので部品は読まない)
                let found: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                for (at, category) in Category::ALL.into_iter().enumerate() {
                    if found["origins"][category.name()] == "マスタ" {
                        given.master[at] = rows_of(&found["names"][category.name()]);
                    }
                }
            }
            let read = one(found, &given, &out)?;
            println!("ブック {count}冊のうち {read}冊を読みました");
        }
        _ => return Err("--cases か --books のどちらかを指してください".into()),
    }
    Ok(())
}

/// 本当の場所。まだ無いフォルダなら、あるところまでをたどる(**作らない**)
fn real(path: &Path) -> Result<PathBuf, Fail> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let path = std::path::absolute(path)?;
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(real(parent)?.join(name)),
        _ => Err("出力先のドライブがありません".into()),
    }
}

/// Windows の Python は、大文字と小文字を分けずに探して並べる
fn key(name: &str) -> String {
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// 下のフォルダまで、`~$` で始まらない xlsx を集める。並びは Python の `sorted(Path)` と同じ
fn walk(root: &Path, folder: &Path, found: &mut Vec<(String, PathBuf)>) -> Result<(), Fail> {
    for entry in folder.read_dir()? {
        let path = entry?.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            walk(root, &path, found)?;
        } else if key(&name).ends_with(".xlsx") && !name.starts_with("~$") {
            let parts: Vec<String> = path
                .strip_prefix(root)?
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            found.push((parts.join("/"), path));
        }
    }
    if folder == root {
        found.sort_by_cached_key(|(name, _)| {
            key(name).split('/').map(String::from).collect::<Vec<_>>()
        });
    }
    Ok(())
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

fn given_of(option: &Value, input: &Path) -> Result<Given, Fail> {
    let mut found = Given {
        line: option["line"].as_str().unwrap_or("").to_string(),
        exclude_worker_of: strings(&option["exclude_worker_of"]),
        exclude_team_of: strings(&option["exclude_team_of"]),
        months: option["months"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let number = |at: usize| row[at].as_u64().unwrap_or(0) as u32;
                let month = csv::Month {
                    year: number(0),
                    month: number(1),
                };
                (month, row[2].as_str().unwrap_or("").to_string())
            })
            .collect(),
        master: Category::ALL.map(|category| rows_of(&option["stop_master"][category.name()])),
        ..Given::default()
    };
    for (at, (shift, ..)) in sheet::SHIFT_BANDS.iter().enumerate() {
        if let Some(minutes) = option["shift_starts"][*shift].as_u64() {
            found.starts.0[at] = minutes as u32;
        }
    }
    if let Some(name) = option["stop_csv"].as_str() {
        found.csv = stop_csv(&input.join(name))?;
    }
    Ok(found)
}

fn stop_csv(path: &Path) -> Result<ReasonCsv, Fail> {
    let raw = std::fs::read(path)?;
    if raw.is_empty() {
        return Err("停止内訳.csv の中身が空(0バイト)です".into());
    }
    Ok(stops::parse_csv(&raw))
}

/// `[[記号, 名前], …]`
fn rows_of(value: &Value) -> Vec<Reason> {
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| Reason {
            code: text(&row[0]),
            label: text(&row[1]),
        })
        .collect()
}

/// 空の欄を省いた辞書。`python_side._plain` と同じ
fn plain<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> serde_json::Map<String, Value> {
    fields
        .into_iter()
        .filter(|(_, v)| !v.is_null() && v != "")
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

fn page_json(page: &sheet::Page) -> Value {
    let mut out = plain([
        ("shift", json!(page.shift)),
        ("page", json!(page.page)),
        ("worker", json!(page.worker)),
        ("day_shift", json!(page.day_shift)),
        ("reason", json!(page.reason)),
        // テストデータの印。シートから読んだものには付かない(日報の画面だけのもの)
        ("test", json!(false)),
    ]);
    let details = page.details.iter().map(|d| {
        let mut row = plain(d.fields().into_iter().map(|(k, v)| (k, json!(v))));
        row.insert("row_no".into(), json!(d.row_no));
        Value::Object(row)
    });
    out.insert("details".into(), details.collect());
    Value::Object(out)
}

fn one(books: Vec<(String, PathBuf)>, given: &Given, out: &Path) -> Result<usize, Fail> {
    let (mut cells_out, mut pages_out, mut pages) = (Vec::new(), Vec::new(), Vec::new());
    let mut read = 0;
    for (name, path) in &books {
        let sheets = match xlsx::read_sheets(&std::fs::read(path)?) {
            Ok(sheets) => sheets,
            Err(reason) => {
                cells_out.push(json!({"book": name, "error": reason.0}));
                pages_out.push(json!({"book": name, "problems": [{"row": 0, "reason": reason.0}]}));
                continue;
            }
        };
        let shown: Vec<Value> = sheets
            .iter()
            .map(|s| json!({"name": s.name, "cells": s.cells}))
            .collect();
        cells_out.push(json!({"book": name, "sheets": shown}));

        let head = sheet::read_head(&sheets[0]);
        let line = match given.line.as_str() {
            "" => lines::guess(&head.line_text).unwrap_or(""),
            chosen => chosen,
        };
        let parsed = sheet::parse(&sheets[0], line, &given.starts);
        pages_out.push(json!({
            "book": name,
            "head": {"report_date": head.report_date, "line_text": head.line_text,
                     "worker": head.worker, "sheet_name": head.sheet_name},
            "line": line,
            "pages": parsed.pages.iter().map(page_json).collect::<Vec<_>>(),
            "notes": parsed.notes,
            "problems": parsed.problems.iter()
                .map(|p| json!({"row": p.row, "reason": p.reason})).collect::<Vec<_>>(),
        }));
        if parsed.problems.is_empty() {
            read += 1;
            pages.extend(parsed.pages); // 読めなかった1冊は、1ページも入れない
        }
    }
    let picked = stops::pick(given.csv.reasons.clone(), given.master.clone());
    let options = Options {
        stops: picked.labels(),
        exclude: exclude_of(given, &pages),
        ..Options::default()
    };
    let mut days: Vec<DaySummary> = Day::group(pages)
        .iter()
        .map(|day| day.summarize(&options))
        .collect();
    // Python 側は作業日を字のまま並べている(10月が8月より先)。部品の並びは日付の順なので、比べる前に揃える
    days.sort_by_cached_key(|d| {
        (
            d.shifts.first().map(|s| s.report_date.clone()),
            d.line.clone(),
        )
    });

    for day in &days {
        csv::write_day(&out.join("csv"), day)?;
    }
    let mut months: BTreeSet<(csv::Month, String)> = given.months.iter().cloned().collect();
    months.extend(
        days.iter()
            .map(|d| (csv::Month::of(d.date), d.line.clone())),
    );
    for (month, line) in months {
        csv::write_month(&out.join("month"), &days, month, &line)?;
    }
    dump(out, "1_cells.json", &json!(cells_out))?;
    dump(out, "2_pages.json", &json!(pages_out))?;
    dump(
        out,
        "3_summary.json",
        &days.iter().flat_map(shifts_json).collect(),
    )?;
    dump(out, "4_stops.json", &stops_json(&days, &picked, &given.csv))?;
    Ok(read)
}

/// 「この直の作業者」の先頭の1人を、除く人(班)にする。`python_side._rules` と同じ
fn exclude_of(given: &Given, pages: &[sheet::Page]) -> Exclude {
    let mut out = Exclude::default();
    for page in pages {
        let Some(name) = names_of(&page.worker).next() else {
            continue;
        };
        if given.exclude_worker_of.contains(&page.shift) {
            out.workers.insert(name.to_string());
        }
        if given.exclude_team_of.contains(&page.shift) {
            out.teams.insert("1".into());
            out.roster.insert(name.to_string(), "1".into());
        }
    }
    out
}

fn shifts_json(day: &DaySummary) -> Vec<Value> {
    let one = |s: &nippou_core::day::ShiftSummary| {
        let mut out = plain([
            ("work_date", json!(s.report_date)),
            ("line_name", json!(s.line)),
            ("shift", json!(s.shift)),
            ("pages", json!(s.pages)),
            ("worker_name", json!(s.worker)),
            ("daytime_operation", json!(s.day_shift)),
            ("reason", json!(s.reason)),
            ("operation_time", json!(s.operational_minutes())),
            ("work_time", json!(s.work_minutes)),
            ("operating_time", json!(s.operating_minutes())),
            ("operating_rate", json!(s.operating_rate())),
            ("equipment_stop_total", json!(s.management_loss)),
            ("setup_stop_total", json!(s.sudden_stop)),
            ("handling_stop_total", json!(s.handling_stop)),
            ("other_stop_total", json!(s.other_stop)),
            ("total_lot_count", json!(s.lot_count)),
            ("coefficient_lot_count", json!(s.coefficient_lot_count)),
            ("total_quantity", json!(s.quantity)),
            ("total_weight", json!(s.weight_kg)),
            ("productivity", json!(s.productivity())),
        ]);
        out.insert("lots".into(), s.lots.iter().map(lot_json).collect());
        Value::Object(out)
    };
    day.shifts.iter().map(one).collect()
}

fn lot_json(lot: &Lot) -> Value {
    macro_rules! fields {
        ($($name:ident)*) => { [$((stringify!($name), json!(lot.$name)),)*] };
    }
    let mut out = plain(
        fields!(page row_no lot_no material_condition dimension incoming_quantity start_hour
        start_minute end_hour end_minute worker_count interleaf packing_quantity packing_package_count vc_type etc
        actual_quantity actual_weight work_time unit_weight coefficient_lot_count purpose_code purpose_name
        delivery_destination packing_spec_no coil_vertical_split coil_horizontal_split hiki_no),
    );
    let stop = |stop: &Stop| {
        Value::Object(plain([
            ("stop_no", json!(stop.no)),
            ("stop_code", json!(stop.code)),
            ("stop_reason", json!(stop.reason)),
            ("stop_kind", json!(stop.kind.name())),
            ("stop_minutes", json!(stop.minutes)),
            ("break_range", json!(stop.break_range)),
        ]))
    };
    out.insert("stops".into(), lot.stops.iter().map(stop).collect());
    Value::Object(out)
}

/// `python_side.CODES` と同じ。見本に出てこなくても分類を確かめる記号
const CODES: [&str; 22] = [
    "0", "1", "99", "９９", "099", "10", "A", "Z", "a", "Ｂ", "ア", "ン", "ヲ", "ｱ", "ー", "あ",
    "A1", "アA", "-", "#", " 0 ", "",
];

fn stops_json(days: &[DaySummary], picked: &Picked, csv: &ReasonCsv) -> Value {
    let used = days
        .iter()
        .flat_map(|d| &d.shifts)
        .flat_map(|s| &s.lots)
        .flat_map(|l| &l.stops);
    let codes = CODES.into_iter().chain(used.map(|s| s.code.as_str()));
    let kinds: serde_json::Map<_, _> = codes
        .map(|code| (code.to_string(), json!(stops::classify(code).name())))
        .collect();
    let (mut names, mut origins) = (serde_json::Map::new(), serde_json::Map::new());
    for (at, category) in Category::ALL.into_iter().enumerate() {
        let rows = picked.reasons[at].iter().map(|r| json!([r.code, r.label]));
        names.insert(category.name().into(), rows.collect());
        let origin = match picked.origins[at] {
            Origin::Csv => "CSV",
            Origin::Master => "マスタ",
            Origin::Nowhere => "",
        };
        origins.insert(category.name().into(), json!(origin));
    }
    let problem = |p: &stops::CsvProblem| json!({"line": p.line, "level": if p.skipped { "skip" } else { "warn" }, "reason": p.reason});
    json!({"kind_of_code": kinds, "names": names, "origins": origins,
           "csv_problems": csv.problems.iter().map(problem).collect::<Vec<_>>()})
}

fn dump(out: &Path, name: &str, value: &Value) -> Result<(), Fail> {
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(name), serde_json::to_string_pretty(value)? + "\n")?;
    Ok(())
}
