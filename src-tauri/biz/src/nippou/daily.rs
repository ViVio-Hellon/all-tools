//! 日ごとの集計CSV を置く(元: `reporting/csv_export.py` の `write_daily_set` と `reporting/csv_legend.py` の `place_month`)
//!
//! 中身は**残してある集計**から作る。画面とグラフが読むのと同じ

use std::path::Path;

use nippou_core::csv::{self, Paths};
use nippou_core::date::Date;
use nippou_core::day::{DaySummary, ShiftSummary};
use serde_json::{json, Value as J};

use super::agg_doors::safe_name;
use super::store::Done;
use super::summary::{Reading, Stop};
use super::{refused, text};
use crate::pyos;

/// 1日ぶん書く。答えは `{files, folder, legend, guide, placed}`。書けなければ `{failed: わけ}`、控えに足りない集計があれば `{lacking: true}`
pub fn answer(given: &J) -> Done<J> {
    let (date, line, base) = (text(given, "date"), text(given, "line"), Path::new(text(given, "base")));
    let Some(date) = Date::parse(date) else { return Ok(put_undated(&spots(base, date, line), line).unwrap_or_else(refused)) };
    let shifts = match Reading::open(given, line)?.shifts(date, date) {
        Ok(found) => found.into_iter().map(|k| k.sum).collect(),
        Err(Stop::Lacking) => return Ok(json!({"lacking": true})),
        Err(Stop::Missing) => return Err("控えがありません".into()),
        Err(Stop::Failed(why)) => return Err(why),
    };
    Ok(put(base, DaySummary { date, line: line.into(), shifts, excluded_pages: 0 }).unwrap_or_else(refused))
}

/// その日の置き場所。作業日を読めなければ、年月のフォルダに分けず、書いてある字のまま名前にする
pub fn spots(base: &Path, date: &str, line: &str) -> Paths {
    if let Some(day) = Date::parse(date) {
        return csv::paths(base, day, line);
    }
    let line = safe_name(line, "Unknown", usize::MAX);
    let folder = base.join(&line).join("集計");
    let file = |kind: &str| folder.join(format!("{kind}_{date}_{line}.csv"));
    Paths { aggregate: file("集計"), detail: file("集計明細"), stops: file("停止内訳"), legend: folder.join("CSVの読み方.txt"), guide: folder.join("計算内容.csv") }
}

/// 作業日を読めない日。見出しだけを書く(集計は、読めない日には作らない)
fn put_undated(paths: &Paths, line: &str) -> Done<J> {
    let any = Date::parse("2000年1月1日").ok_or("作業日を読めません")?;
    let day = DaySummary { date: any, line: line.into(), shifts: vec![], excluded_pages: 0 };
    let files = put_files(paths, [csv::aggregate(&day), csv::detail(&day), csv::stops(&day)])?;
    let legend = String::from_utf8_lossy(&csv::legend(any)).replacen("  (2000年1月)", "", 1).into_bytes();
    let placed = place_both([(&paths.legend, legend), (&paths.guide, csv::guide())])?;
    Ok(told(files, paths, &placed))
}

fn put(base: &Path, mut day: DaySummary) -> Done<J> {
    let paths = csv::paths(base, day.date, &day.line);
    let aggregate = csv::aggregate(&day);
    let detail = if twice(&day) { csv::detail(&woven(&day)) } else { csv::detail(&day) };
    by_first_lot(&mut day);
    let stops = csv::stops(&day);
    let files = put_files(&paths, [aggregate, detail, stops])?;
    let placed = place(day.date, &paths.legend, &paths.guide)?;
    Ok(told(files, &paths, &placed))
}

fn put_files(paths: &Paths, bodies: [Vec<u8>; 3]) -> Done<serde_json::Map<String, J>> {
    let mut files = serde_json::Map::new();
    for ((kind, path), body) in [("aggregate", &paths.aggregate), ("detail", &paths.detail), ("stop", &paths.stops)].into_iter().zip(bodies) {
        write(path, &body)?;
        files.insert(kind.into(), json!([path.display().to_string(), records(&body)]));
    }
    Ok(files)
}

fn told(files: serde_json::Map<String, J>, paths: &Paths, placed: &[String]) -> J {
    let show = |p: &Path| p.display().to_string();
    json!({"files": files, "folder": show(&paths.aggregate.with_file_name("")).trim_end_matches(['/', '\\']), "legend": show(&paths.legend), "guide": show(&paths.guide), "placed": placed})
}

/// 年月のフォルダの説明2つを、無いか中身が違うときだけ置く。置いたもの
pub fn place(month: Date, legend: &Path, guide: &Path) -> Done<Vec<String>> {
    place_both([(legend, csv::legend(month)), (guide, csv::guide())])
}

fn place_both(both: [(&Path, Vec<u8>); 2]) -> Done<Vec<String>> {
    let mut placed = Vec::new();
    for (path, body) in both {
        if !same(path, &body) {
            write(path, &body)?;
            placed.push(path.display().to_string());
        }
    }
    Ok(placed)
}

fn write(path: &Path, body: &[u8]) -> Done<()> {
    let folder = path.parent().unwrap_or(path);
    pyos::make_dirs(folder)?;
    std::fs::write(path, body).map_err(|e| pyos::open_text(&e, path))
}

/// 置いてある説明が同じか(BOM は有っても無くてもよい)
fn same(path: &Path, body: &[u8]) -> bool {
    let plain = |b: &[u8]| b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b).to_vec();
    std::fs::read(path).is_ok_and(|now| plain(&now) == plain(body))
}

/// 見出しを除いた行の数。`"` の中の改行は数えない
fn records(body: &[u8]) -> usize {
    let (mut inside, mut found) = (false, 0);
    for c in body {
        match c {
            b'"' => inside = !inside,
            b'\n' if !inside => found += 1,
            _ => {}
        }
    }
    found - 1
}

/// 同じ直が、日付の2通りの書き方(`8月1日` と `8月01日`)で入っているか
pub fn twice(day: &DaySummary) -> bool {
    day.shifts.windows(2).any(|w| w[0].shift == w[1].shift)
}

/// 同じ直の明細を、ページ → 行 の順に並べ直した形(明細の CSV にだけ使う)
pub fn woven(day: &DaySummary) -> DaySummary {
    let mut shifts: Vec<ShiftSummary> = Vec::new();
    for group in day.shifts.chunk_by(|a, b| a.shift == b.shift) {
        let mut lots: Vec<(&ShiftSummary, _)> = group.iter().flat_map(|s| s.lots.iter().map(move |lot| (s, lot))).collect();
        lots.sort_by_key(|(_, lot)| (lot.page, lot.row_no));
        shifts.extend(lots.into_iter().map(|(s, lot)| ShiftSummary { lots: vec![lot.clone()], ..s.clone() }));
    }
    DaySummary { shifts, ..day.clone() }
}

/// 同じ直の中は、先に出てくる明細の順にする(停止の CSV が直をまとめる順)
pub fn by_first_lot(day: &mut DaySummary) {
    for group in day.shifts.chunk_by_mut(|a, b| a.shift == b.shift) {
        group.sort_by_key(|s| s.lots.iter().map(|l| (l.page, l.row_no)).min().unwrap_or((u32::MAX, 0)));
    }
}
