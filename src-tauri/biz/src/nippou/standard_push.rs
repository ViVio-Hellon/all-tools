//! 送った直の作業を、共有の標準作業時間へ溜めて、そのラインの標準を出し直す(元: `services/standard_time.py` の `flush`)
//!
//! 直ごとに消して入れ直すので、**同じ直を2度送っても増えない**。全部で1つの取引

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use nippou_core::day::{Lot, ShiftSummary};
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

use super::push::{add_columns, shift_keys, Write};
use super::rest::{self, Line};
use super::standard::{line_samples, normalize_size, standards, team_names, team_of, Groups, Sample, Standard, SAMPLES, STANDARDS, TEAM_UNKNOWN};
use super::store::{Key, Store};
use super::text;
use crate::connection::open_rw;
use crate::log;
use crate::pynum::{format_g, strip, Value};
use crate::pyos::file_name;
use crate::source_db::quote_identifier as quote;
use crate::sqlite_toolkit::error_text;

const NAME: &str = "nippou.services.standard_time";
const SAMPLE_COLUMNS: [&str; 28] = [
    "報告日", "ライン", "直", "ページ", "行番号", "班", "作業者", "LOT", "用途コード", "用途名", "包装仕様NO", "サイズ", "寸法(日報のまま)", "梱包数", "枚数", "作業人数", "作業時間(分)", "停止時間(分)",
    "休憩(分)", "休憩の時刻", "休憩の確かめ", "人分", "梱包あたり人分", "枚あたり人分", "標準に数える", "数えない理由", "端末", "記録日時",
];
const STANDARD_COLUMNS: [&str; 17] = [
    "ライン", "班", "用途コード", "用途名", "包装仕様NO", "サイズ", "件数", "標準(人分/梱包)", "平均(人分/梱包)", "最小(人分/梱包)", "最大(人分/梱包)", "標準(人分/枚)", "平均(人分/枚)", "最小(人分/枚)", "最大(人分/枚)",
    "仮", "更新日時",
];

fn t(v: &str) -> Value {
    Value::Text(v.into())
}

/// 2つの表が無ければ作り、足りない列を足す
fn tables(conn: &Connection) -> rusqlite::Result<()> {
    let mut added = Vec::new();
    for (table, columns, key) in [(SAMPLES, &SAMPLE_COLUMNS[..], &["報告日", "ライン", "直", "ページ", "行番号"]), (STANDARDS, &STANDARD_COLUMNS[..], &["ライン", "班", "用途コード", "包装仕様NO", "サイズ"])] {
        let list = |names: &[&str]| names.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ");
        conn.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {} ({}, PRIMARY KEY ({}))", quote(table), list(columns), list(key)))?;
        added.extend(add_columns(conn, table, columns)?.into_iter().map(|c| format!("{table}.{c}")));
    }
    if !added.is_empty() {
        log::info(NAME, &format!("標準作業時間の表に列を足しました: {}", added.join(", ")));
    }
    Ok(())
}

fn put(conn: &Connection, table: &str, columns: &[&str], values: &[Value]) -> rusqlite::Result<()> {
    let names = columns.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ");
    conn.prepare_cached(&format!("INSERT OR REPLACE INTO {} ({names}) VALUES ({})", quote(table), vec!["?"; columns.len()].join(", ")))?.execute(params_from_iter(values)).map(|_| ())
}

/// 集計の1行を、休憩を確かめる形へ
fn line_of(d: &Lot) -> Line {
    let two = |v: Option<i64>| v.map_or_else(String::new, |n| n.to_string());
    Line {
        page: d.page.into(), row_no: d.row_no.into(), times: [two(d.start_hour), two(d.start_minute), two(d.end_hour), two(d.end_minute)],
        stops: d.stops.iter().take(5).map(|s| (s.code.clone(), format_g(s.minutes, 6))).collect(),
        range: d.stops.iter().map(|s| s.break_range.as_str()).find(|r| !strip(r).is_empty()).unwrap_or("").into(),
    }
}

/// 直1つの作業。`window` は、その直の時間(0時からの分)
fn samples(sum: &ShiftSummary, worker: &str, team: &str, window: Option<(i64, i64)>) -> Vec<Sample> {
    let lines: Vec<Line> = sum.lots.iter().map(line_of).collect();
    let issues = rest::shift_issues(&lines, window, &sum.shift);
    let trimmed = |v: &str| strip(v).to_string();
    sum.lots.iter().zip(&lines).zip(issues).map(|((d, line), issues)| Sample {
        report_date: sum.report_date.clone(), line: sum.line.clone(), shift: sum.shift.clone(), page: d.page.into(), row_no: d.row_no.into(), team: team.into(), worker: worker.into(), lot_no: d.lot_no.clone(),
        purpose_code: trimmed(&d.purpose_code), purpose_name: trimmed(&d.purpose_name), spec_no: trimmed(&d.packing_spec_no), size: normalize_size(&d.dimension), dimension: trimmed(&d.dimension),
        packages: d.packing_package_count, sheets: d.actual_quantity, workers: d.worker_count, work_minutes: d.work_time, stop_minutes: crate::pynum::sum(d.stops.iter().map(|s| s.minutes)),
        break_minutes: line.minutes(), break_range: rest::normalize(&line.range), break_issue: issues.into_iter().next().unwrap_or_default(),
    }).collect()
}

fn sample_values(s: &Sample, terminal: &str, now: &str) -> Vec<Value> {
    let (f, some) = (Value::Float, |v: Option<f64>| v.map_or(Value::Null, Value::Float));
    vec![
        t(&s.report_date), t(&s.line), t(&s.shift), Value::Int(s.page), Value::Int(s.row_no), t(&s.team), t(&s.worker), t(&s.lot_no), t(&s.purpose_code), t(&s.purpose_name), t(&s.spec_no), t(&s.size), t(&s.dimension),
        f(s.packages), f(s.sheets), f(s.workers), f(s.work_minutes), f(s.stop_minutes), f(s.break_minutes), t(&s.break_range), t(&s.break_issue), f(s.person_minutes()), some(s.per_package()), some(s.per_sheet()),
        Value::Int(s.usable().into()), t(&s.excluded_reason()), t(terminal), t(now),
    ]
}

fn standard_values(st: &Standard, now: &str) -> Vec<Value> {
    let some = |v: Option<f64>| v.map_or(Value::Null, Value::Float);
    let [line, team, purpose, spec, size] = &st.key;
    let (p, s) = (st.per_package, st.per_sheet);
    vec![
        t(line), t(team), t(purpose), t(&st.purpose_name), t(spec), t(size), Value::Int(st.count as i64), some(p.median), some(p.mean), some(p.low), some(p.high), some(s.median), some(s.mean), some(s.low), some(s.high),
        Value::Int(st.provisional().into()), t(now),
    ]
}

/// 名簿を読めないとき: 共有にいまある、その直の班。同じ作業者で、班が1つに決まるときだけ
fn kept_team(conn: &Connection, key: &Key, worker: &str) -> rusqlite::Result<Option<String>> {
    let mut st = conn.prepare(&format!("SELECT DISTINCT COALESCE(班, ''), COALESCE(作業者, '') FROM {} WHERE 報告日=? AND ライン=? AND 直=?", quote(SAMPLES)))?;
    let found: Vec<(String, String)> = st.query_map([&key.0, &key.1, &key.2], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok(match &found[..] {
        [(team, who)] if who == worker && !team.is_empty() && team != TEAM_UNKNOWN => Some(team.clone()),
        _ => None,
    })
}

/// 渡された直を、いまの手元の集計から共有へ写す。答えの `error` が空でなければ、何も書いていない
pub fn flush(given: &J, store: &Store, path: &Path, now: &str) -> Result<J, String> {
    let keys = shift_keys(&given["keys"]);
    let roster: HashMap<String, String> = given["roster"].as_object().into_iter().flatten().filter_map(|(n, v)| Some((n.clone(), v.as_str()?.to_string()))).collect();
    let (terminal, unread) = (text(given, "terminal"), given["roster_unread"] == true);
    let mut shifts = Vec::new();
    for (key, window) in keys.iter().zip(given["windows"].as_array().ok_or("直の時間がありません")?) {
        let window = window[0].as_i64().zip(window[1].as_i64());
        shifts.push((key, match store.kept_shift(key)? {
            Some((sum, _)) => {
                let names = store.shift_workers(key)?.join(" ");
                let worker = if names.is_empty() { sum.worker.clone() } else { names };
                samples(&sum, &worker, &team_of(&worker, &roster), window)
            }
            None => Vec::new(),
        }));
    }
    let refused = |error: String| {
        log::warn(NAME, &format!("標準作業時間: {error}"));
        Ok(json!({"error": error}))
    };
    let conn = match open_rw(path, true, None, Duration::from_secs(10)) {
        Ok(conn) => conn,
        Err(e) => return refused(format!("{} を開けません(共有のフォルダに書けるか確かめてください): {e}", file_name(path))),
    };
    let lines: BTreeSet<&str> = keys.iter().map(|k| k.1.as_str()).collect();
    let work = || -> rusqlite::Result<[usize; 3]> {
        let (mut write, mut rows, mut made, mut kept) = (Write::new(&conn), 0, 0, 0);
        tables(&conn)?;
        write.begin()?;
        for (key, mut list) in shifts {
            if let (true, Some(first)) = (unread, list.first()) {
                if let Some(team) = kept_team(&conn, key, &first.worker)? {
                    list.iter_mut().for_each(|s| s.team = team.clone());
                    kept += 1;
                }
            }
            conn.execute(&format!("DELETE FROM {} WHERE 報告日=? AND ライン=? AND 直=?", quote(SAMPLES)), [&key.0, &key.1, &key.2])?;
            for s in &list {
                put(&conn, SAMPLES, &SAMPLE_COLUMNS, &sample_values(s, terminal, now))?;
            }
            rows += list.len();
        }
        for line in &lines {
            let all = line_samples(&conn, line)?;
            let found = standards(&Groups::of(&all, team_names));
            conn.execute(&format!("DELETE FROM {} WHERE ライン=?", quote(STANDARDS)), [line])?;
            for st in &found {
                put(&conn, STANDARDS, &STANDARD_COLUMNS, &standard_values(st, now))?;
            }
            made += found.len();
        }
        write.commit()?;
        Ok([rows, made, kept])
    };
    match work() {
        Ok([rows, made, kept]) => Ok(json!({"error": "", "rows": rows, "standards": made, "kept_teams": kept, "lines": lines})),
        Err(e) => refused(format!("{} に書けませんでした: {}", file_name(path), error_text(&e))),
    }
}
