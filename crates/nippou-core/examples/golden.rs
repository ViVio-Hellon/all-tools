//! 部品を動かして、`golden/python_side.py` と同じ形のファイルを書く(比べるための道具)
//!
//! ```text
//! cargo run --example golden -- --cases golden/cases --out <フォルダ>
//! cargo run --release --example golden -- --books <フォルダ> --out <フォルダ> [--line ..]
//! ```
//!
//! 実物のブックは読むだけです。画面には冊数だけを出し、中身は出しません。

use std::path::{Path, PathBuf};

use nippou_core::xlsx;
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
                let books = option["books"].as_array().ok_or("books がありません")?;
                let books = books
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|n| (n.to_string(), input.join(n)))
                    .collect();
                one(books, &out.join(folder.file_name().unwrap_or_default()))?;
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
            let read = one(found, &out)?;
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

fn one(books: Vec<(String, PathBuf)>, out: &Path) -> Result<usize, Fail> {
    let mut cells = Vec::new();
    let mut read = 0;
    for (name, path) in &books {
        match xlsx::read_sheets(&std::fs::read(path)?) {
            Ok(sheets) => {
                read += 1;
                let sheets: Vec<Value> = sheets
                    .iter()
                    .map(|s| json!({"name": s.name, "cells": s.cells}))
                    .collect();
                cells.push(json!({"book": name, "sheets": sheets}));
            }
            Err(reason) => cells.push(json!({"book": name, "error": reason.0})),
        }
    }
    dump(out, "1_cells.json", &json!(cells))?;
    Ok(read)
}

fn dump(out: &Path, name: &str, value: &Value) -> Result<(), Fail> {
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join(name), serde_json::to_string_pretty(value)? + "\n")?;
    Ok(())
}
