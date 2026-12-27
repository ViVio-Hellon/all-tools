//! 部品を動かして、`golden/python_side.py` と同じ形のファイルを書く(比べるための道具)
//!
//! ```text
//! cargo run --example golden -- --cases golden/cases --out <フォルダ>
//! cargo run --release --example golden -- --books <フォルダ> --out <フォルダ> [--line ..]
//! ```
//!
//! 実物のブックは読むだけです。画面には冊数だけを出し、中身は出しません。

use std::path::{Path, PathBuf};

use nippou_core::{lines, sheet, xlsx};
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
}

/// 部品へ渡すもの(`golden/cases/*/input/option.json` と同じ中身)
#[derive(Default)]
struct Given {
    line: String,
    starts: sheet::ShiftStarts,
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
            _ => return Err(format!("知らない指定です: {name}").into()),
        }
    }
    Ok(found)
}

fn run() -> Result<(), Fail> {
    let args = args()?;
    let out = args.out.as_deref().ok_or("--out を指してください")?;
    if out.exists() && out.read_dir()?.next().is_some() {
        return Err("出力先が空ではありません。空のフォルダを指してください".into());
    }
    std::fs::create_dir_all(out)?;
    let out = out.canonicalize()?;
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
                    &given_of(&option),
                    &out.join(folder.file_name().unwrap_or_default()),
                )?;
            }
        }
        (None, Some(books)) => {
            let books = books.canonicalize()?;
            // 作業者名・納入先が入るので、リポジトリの中には置かせない
            let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .canonicalize()?;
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
            let given = Given {
                line: args.line,
                ..Given::default()
            };
            let read = one(found, &given, &out)?;
            println!("ブック {count}冊のうち {read}冊を読みました");
        }
        _ => return Err("--cases か --books のどちらかを指してください".into()),
    }
    Ok(())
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
        } else if name.to_lowercase().ends_with(".xlsx") && !name.starts_with("~$") {
            let parts: Vec<String> = path
                .strip_prefix(root)?
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            found.push((parts.join("/"), path));
        }
    }
    if folder == root {
        // Windows の Python は大文字と小文字を分けずに並べる
        let key = |name: &str| {
            if cfg!(windows) {
                name.to_lowercase()
            } else {
                name.to_string()
            }
        };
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

fn given_of(option: &Value) -> Given {
    let mut starts = sheet::ShiftStarts::default();
    for (at, (shift, ..)) in sheet::SHIFT_BANDS.iter().enumerate() {
        if let Some(minutes) = option["shift_starts"][*shift].as_u64() {
            starts.0[at] = minutes as u32;
        }
    }
    Given {
        line: option["line"].as_str().unwrap_or("").to_string(),
        starts,
    }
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
    let (mut cells_out, mut pages_out) = (Vec::new(), Vec::new());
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
        }
    }
    dump(out, "1_cells.json", &json!(cells_out))?;
    dump(out, "2_pages.json", &json!(pages_out))?;
    Ok(read)
}

fn dump(out: &Path, name: &str, value: &Value) -> Result<(), Fail> {
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(name), serde_json::to_string_pretty(value)? + "\n")?;
    Ok(())
}
