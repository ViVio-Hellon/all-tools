//! 手元DB へ書く(元: `db/repository.py` の書く口と、`services/summary.py` の集計の作り直し)
//!
//! - 1回の頼みは、1つの取引。途中で失敗したら何も残らない。混んでいれば待ってやり直す
//! - 保存・送れた印・消したときは、控え(LocalBackup)へ写す待ちも、**同じ取引の中で**入れる
//! - 中身が共有へ出したときと同じに戻ったら、送り直しの印(`dirty`)を立てない

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::NaiveDateTime;
use nippou_core::day::Lot;
use nippou_core::stops::Kind;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

use super::push::{page_keys, shift_keys, Write};
use super::store::{raw, why, Done, Key, Kept, PageKey, Store, HISTORY};
use super::summary::{first_file, rebuilt, Fill, Made};
use super::text;
use crate::log;
use crate::pynum::{repr, strip, Value};
use crate::sqlite_toolkit::{error_text, is_lock_error};

const SUMMARY: &str = "nippou.services.summary";
const RETRIES: u64 = 3;

type Sql<T> = rusqlite::Result<T>;

/// 見出しの、打つ欄。**並びは指紋の決まり**
pub const HEAD: [&str; 7] = ["worker", "day_shift", "count", "weight_kg", "lot_count", "coefficient_lot_count", "reason"];
/// 明細の、指紋に入る欄。④⑤は、打ってある行だけ後ろに足す(前の版の指紋と変わらないように)
const PRINTED: [&str; 31] = [
    "lot", "zai", "siz", "ken", "kz", "kh", "sz", "sh", "hit", "ai", "mai", "tut", "vc", "et", "s", "th", "ss", "ths", "sth", "tht", "con", "wei", "tim", "uni", "others1", "others2", "others3", "others4",
    "others5", "others6", "keisu",
];
const PRINTED45: [&str; 4] = ["s4", "th4", "s5", "th5"];
/// 手元だけで持つ欄
const OWN: [&str; 4] = ["reason", "hiki_no", "box_course", "break_range"];

pub fn iso(now: NaiveDateTime) -> String {
    now.format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// 指紋(元: `logic/fingerprint.digest`)
fn digest(rows: &[Vec<String>]) -> String {
    let body = rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n");
    Sha256::digest(body.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// JSON の値を、そのままの型で
fn cell(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Int((*b).into()),
        J::Number(n) => n.as_i64().map_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0)), Value::Int),
        J::String(t) => Value::Text(t.clone()),
        other => Value::Text(other.to_string()),
    }
}

fn shown(v: &J) -> String {
    match cell(v) {
        Value::Null => String::new(),
        v => strip(&v.py_str()).into(),
    }
}

/// ページの指紋
fn page_print(head: &J, rows: &[J]) -> String {
    let all = |one: &J, names: &[&str]| names.iter().map(|n| shown(&one[*n])).collect::<Vec<_>>();
    let mut out = vec![all(head, &HEAD)];
    let mut sorted: Vec<&J> = rows.iter().collect();
    sorted.sort_by_key(|r| r["row_no"].as_i64().unwrap_or(0));
    for row in sorted {
        let (mut values, added) = (all(row, &PRINTED), all(row, &PRINTED45));
        if added.iter().any(|v| !v.is_empty()) {
            values.extend(added);
        }
        if values.iter().any(|v| !v.is_empty()) {
            values.insert(0, shown(&row["row_no"]));
            out.push(values);
        }
    }
    digest(&out)
}

/// 分けて数えている「その他停止」は、共有の形では管理ロスに入る
fn fixed(kind: Kind) -> &'static str {
    if kind == Kind::Other { Kind::Management.name() } else { kind.name() }
}

/// 集計の指紋(元: `summary_fingerprint(*fixed_columns(...))`)
fn summary_print(k: &Kept) -> String {
    let s = &k.sum;
    let t = |v: &str| strip(v).to_string();
    let n = |v: Option<i64>| v.map_or(String::new(), |n| n.to_string());
    let coefficient = if s.lots.is_empty() { "0".into() } else { repr(s.coefficient_lot_count) };
    let mut out = vec![vec![
        t(&s.report_date), t(&s.line), t(&s.shift), s.pages.to_string(), t(&s.worker), t(&s.day_shift), t(&s.reason), repr(k.operation), repr(s.work_minutes), repr(k.operating), repr(k.rate),
        repr(s.management_loss + s.other_stop), repr(s.sudden_stop), repr(s.handling_stop), s.lot_count.to_string(), coefficient, repr(s.quantity), repr(s.weight_kg), repr(k.productivity),
    ]];
    for l in &s.lots {
        out.push(vec![
            l.page.to_string(), l.row_no.to_string(), t(&l.lot_no), t(&l.material_condition), t(&l.dimension), repr(l.incoming_quantity), n(l.start_hour), n(l.start_minute), n(l.end_hour), n(l.end_minute), repr(l.worker_count),
            t(&l.interleaf), repr(l.packing_quantity), repr(l.packing_package_count), t(&l.vc_type), repr(l.actual_quantity), repr(l.actual_weight), repr(l.work_time), repr(l.unit_weight), repr(l.coefficient_lot_count), t(&l.purpose_code),
            t(&l.purpose_name), t(&l.delivery_destination), t(&l.packing_spec_no), t(&l.etc), t(&l.coil_vertical_split), t(&l.coil_horizontal_split), t(&l.hiki_no),
        ]);
        out.extend(l.stops.iter().map(|s| vec![s.no.to_string(), "0".into(), t(&s.code), t(&s.reason), fixed(s.kind).into(), repr(s.minutes)]));
    }
    digest(&out)
}

pub fn key_params((date, line, shift, page): &PageKey) -> [Value; 4] {
    [Value::Text(date.clone()), Value::Text(line.clone()), Value::Text(shift.clone()), Value::Int(*page)]
}

pub const THE_PAGE: &str = "report_date=? AND line=? AND shift=? AND page=?";

/// 取引を1つ。混んでいれば 1秒・2秒・3秒 待ってやり直す
pub fn written<T>(conn: &Connection, work: impl Fn(&Connection) -> Sql<T>) -> Done<T> {
    let mut count = 0;
    loop {
        let mut tx = Write::new(conn);
        match tx.begin().and_then(|()| work(conn)).and_then(|v| tx.commit().map(|()| v)) {
            Ok(v) => return Ok(v),
            Err(e) if count < RETRIES && is_lock_error(&error_text(&e)) => {
                count += 1;
                std::thread::sleep(Duration::from_secs(count));
            }
            Err(e) => return Err(why(e)),
        }
    }
}

/// 控えへ写す待ちに入れる。入れるたびに違う印にする(写しているあいだに打ち直した分を、消さないため)
fn queue(conn: &Connection, key: &PageKey, now: NaiveDateTime) -> Sql<()> {
    static N: AtomicU64 = AtomicU64::new(1);
    let stamp = format!("{}#{}-{:012}", now.format("%Y-%m-%dT%H:%M:%S%.6f"), std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let mut given = key_params(key).to_vec();
    given.push(Value::Text(stamp));
    conn.prepare_cached("INSERT OR REPLACE INTO backup_pending (report_date, line, shift, page, queued_at) VALUES (?, ?, ?, ?, ?)")?.execute(params_from_iter(given)).map(|_| ())
}

pub fn queue_all(conn: &Connection, keys: &[PageKey], now: NaiveDateTime) -> Done<()> {
    if keys.is_empty() { Ok(()) } else { written(conn, |c| keys.iter().try_for_each(|k| queue(c, k, now))) }
}

pub fn drop_page(conn: &Connection, key: &PageKey) -> Sql<()> {
    for table in ["daily_detail", "daily_header"] {
        conn.prepare_cached(&format!("DELETE FROM {table} WHERE {THE_PAGE}"))?.execute(params_from_iter(key_params(key)))?;
    }
    Ok(())
}

/// そのページがテストデータか。言われたとおり → 前の印のまま → 同じ直のほかのページと同じ → いまテストモードか
fn test_mark(conn: &Connection, key: &PageKey, before: Option<i64>, told: &J, mode: bool) -> Sql<i64> {
    if let Some(told) = told.as_bool() {
        return Ok(told.into());
    }
    if let Some(mark) = before {
        return Ok(mark);
    }
    let (pages, mark): (i64, Option<i64>) = conn.query_row("SELECT COUNT(*), MAX(test_mark) FROM daily_header WHERE report_date=? AND line=? AND shift=?", [&key.0, &key.1, &key.2], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(if pages > 0 { mark.unwrap_or(0) } else { mode.into() })
}

/// 1ページを保存する(入れ替える)
pub fn save(conn: &Connection, given: &J, now: NaiveDateTime) -> Done<J> {
    let (head, rows) = (&given["head"], given["rows"].as_array().map_or(&[][..], Vec::as_slice));
    let key: PageKey = (text(head, "report_date").into(), text(head, "line").into(), text(head, "shift").into(), head["page"].as_i64().unwrap_or(1));
    let (print, saved_at) = (page_print(head, rows), iso(now));
    let (dirty, test) = written(conn, |conn| {
        let before = conn.query_row(&format!("SELECT synced_at, synced_hash, base_hash, test_mark FROM daily_header WHERE {THE_PAGE}"), params_from_iter(key_params(&key)), |r| {
            Ok((raw(r.get_ref(0)?), r.get::<_, Option<String>>(1)?.unwrap_or_default(), raw(r.get_ref(2)?), r.get::<_, Option<i64>>(3)?.unwrap_or(0)))
        }).optional()?;
        let test = test_mark(conn, &key, before.as_ref().map(|b| b.3), &given["test"], given["mode"] == true)?;
        let (synced_at, sent, base, _) = before.unwrap_or((Value::Null, String::new(), Value::Null, 0));
        let same = !sent.is_empty() && sent == print;
        drop_page(conn, &key)?;
        let mut cells = key_params(&key).to_vec();
        cells.extend(HEAD.iter().map(|n| cell(&head[*n])));
        cells.extend([Value::Text(saved_at.clone()), Value::Int((!same).into()), if same { synced_at } else { Value::Null }, Value::Text(print.clone()), Value::Text(sent), cell(&given["pc"]), base, Value::Int(test)]);
        let marks = |n: usize| vec!["?"; n].join(",");
        conn.execute(&format!("INSERT INTO daily_header (report_date, line, shift, page, {}, saved_at, dirty, synced_at, content_hash, synced_hash, saved_pc, base_hash, test_mark) VALUES ({})", HEAD.join(", "), marks(cells.len())),
                     params_from_iter(cells))?;
        let names: Vec<&str> = [&PRINTED[..], &PRINTED45, &OWN].concat();
        let mut st = conn.prepare_cached(&format!("INSERT INTO daily_detail (report_date, line, shift, page, row_no, {}) VALUES ({})", names.join(", "), marks(names.len() + 5)))?;
        for row in rows {
            let mut cells = key_params(&key).to_vec();
            cells.push(cell(&row["row_no"]));
            cells.extend(names.iter().map(|n| cell(&row[*n])));
            st.execute(params_from_iter(cells))?;
        }
        queue(conn, &key, now)?;
        Ok((!same, test != 0))
    })?;
    Ok(json!({"saved_at": saved_at, "dirty": dirty, "test": test}))
}

/// 直の集計を残す(入れ替える)。中身が共有へ送ったものと同じなら、送り直さない
fn keep(conn: &Connection, made: &Kept, now: NaiveDateTime) -> Done<()> {
    let (s, print, now) = (&made.sum, summary_print(made), iso(now));
    written(conn, |conn| {
        let old = conn.query_row("SELECT id, created_at, synced_at, synced_hash FROM packing_report WHERE work_date=? AND line_name=? AND shift=?", [&s.report_date, &s.line, &s.shift], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, raw(r.get_ref(2)?), r.get::<_, Option<String>>(3)?.unwrap_or_default()))
        }).optional()?;
        if let Some((id, ..)) = &old {
            conn.execute("DELETE FROM packing_report WHERE id=?", [id])?;
        }
        let (_, created, synced_at, sent) = old.unwrap_or((0, now.clone(), Value::Null, String::new()));
        let same = !sent.is_empty() && sent == print;
        conn.execute("INSERT INTO packing_report (work_date, line_name, shift, pages, worker_name, daytime_operation, reason, operation_time, work_time, operating_time, operating_rate, equipment_stop_total, setup_stop_total, handling_stop_total, \
                      total_lot_count, coefficient_lot_count, total_quantity, total_weight, productivity, other_stop_total, dirty, synced_at, content_hash, synced_hash, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                     params![s.report_date, s.line, s.shift, s.pages as i64, s.worker, s.day_shift, s.reason, made.operation, s.work_minutes, made.operating, made.rate, s.management_loss, s.sudden_stop, s.handling_stop, s.lot_count as i64,
                             s.coefficient_lot_count, s.quantity, s.weight_kg, made.productivity, s.other_stop, !same, if same { synced_at } else { Value::Null }, print, sent, created, now])?;
        let report = conn.last_insert_rowid();
        s.lots.iter().try_for_each(|l| keep_lot(conn, report, l, &now))
    })
}

fn keep_lot(conn: &Connection, report: i64, l: &Lot, now: &str) -> Sql<()> {
    conn.prepare_cached("INSERT INTO packing_report_detail (report_id, page, row_no, lot_no, material_condition, dimension, incoming_quantity, start_hour, start_minute, end_hour, end_minute, worker_count, interleaf, packing_quantity, packing_package_count, \
                         vc_type, actual_quantity, actual_weight, work_time, unit_weight, coefficient_lot_count, purpose_code, purpose_name, delivery_destination, packing_spec_no, etc, coil_vertical_split, coil_horizontal_split, hiki_no, created_at, updated_at) \
                         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?
        .execute(params![report, l.page, l.row_no, l.lot_no, l.material_condition, l.dimension, l.incoming_quantity, l.start_hour, l.start_minute, l.end_hour, l.end_minute, l.worker_count, l.interleaf, l.packing_quantity, l.packing_package_count, l.vc_type,
                         l.actual_quantity, l.actual_weight, l.work_time, l.unit_weight, l.coefficient_lot_count, l.purpose_code, l.purpose_name, l.delivery_destination, l.packing_spec_no, l.etc, l.coil_vertical_split, l.coil_horizontal_split, l.hiki_no, now, now])?;
    let detail = conn.last_insert_rowid();
    let mut st = conn.prepare_cached("INSERT INTO packing_stop_detail (detail_id, stop_no, stop_code, stop_reason, stop_kind, stop_minutes, break_range, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?)")?;
    l.stops.iter().try_for_each(|s| st.execute(params![detail, s.no, s.code, s.reason, s.kind.name(), s.minutes, s.break_range, now, now]).map(|_| ()))
}

fn drop_report(conn: &Connection, (date, line, shift): &Key) -> Done<bool> {
    written(conn, |c| c.execute("DELETE FROM packing_report WHERE work_date=? AND line_name=? AND shift=?", [date, line, shift])).map(|n| n > 0)
}

/// 直の集計を作り直して残す。テストの直・ページの無い直は消す。残したら true
pub fn refresh(store: &Store, key: &Key, fill: &Fill, now: NaiveDateTime) -> Done<bool> {
    let (date, line, shift) = key;
    let gone = |what: &str| -> Done<bool> {
        if drop_report(store.conn(), key)? {
            log::info(SUMMARY, &format!("{what} {date}/{line}/{shift}"));
        }
        Ok(false)
    };
    match rebuilt(store, fill, key)? {
        Made::Test => gone("テストの直なので集計を消しました"),
        Made::Empty => gone("ページの無くなった直の集計を消しました"),
        Made::Shift(made) => keep(store.conn(), &made, now).map(|()| true),
    }
}

/// 渡された表の行を、列の並びのとおりに入れる
fn insert_rows(conn: &Connection, how: &str, table: &str, columns: &[&str], rows: &[J]) -> Done<()> {
    let sql = format!("{how} INTO {table} ({}) VALUES ({})", columns.join(", "), vec!["?"; columns.len()].join(", "));
    written(conn, |c| {
        let mut st = c.prepare_cached(&sql)?;
        rows.iter().try_for_each(|row| st.execute(params_from_iter(columns.iter().map(|n| cell(&row[*n])))).map(|_| ()))
    })
}

const REMOVAL: [&str; 17] = ["id", "report_date", "line", "shift", "page", "removed_at", "terminal", "login", "reason", "rows", "content_hash", "test_mark", "was_sent", "kept_file", "shared", "shared_at", "shared_detail"];
/// 集計CSV を書けていない日
pub const OWED: &str = "CREATE TABLE IF NOT EXISTS csv_owed ( report_date TEXT NOT NULL, line TEXT NOT NULL, at TEXT, error TEXT, PRIMARY KEY (report_date, line))";

pub fn answer(given: &J, now: NaiveDateTime) -> Result<J, String> {
    let store = Store::open(first_file(&given["places"]))?;
    let conn = store.conn();
    let (pages, shifts) = (page_keys(&given["keys"]), shift_keys(&given["keys"]));
    let rows = given["rows"].as_array().map_or(&[][..], Vec::as_slice);
    let get = |name: &str| cell(&given[name]);
    let one = |sql: &str, values: &[Value]| written(conn, |c| c.execute(sql, params_from_iter(values)));
    let each = |sql: &str, values: &[Vec<Value>]| written(conn, |c| values.iter().try_for_each(|v| c.execute(sql, params_from_iter(v)).map(|_| ())));
    let ids = || given["ids"].as_array().into_iter().flatten().map(cell);
    let at = Value::Text(iso(now));
    match text(given, "act") {
        "save" => return save(conn, given, now),
        "delete_page" => {
            let key = pages.first().ok_or("ページが決まっていません")?;
            let found: bool = conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM daily_header WHERE {THE_PAGE})"), params_from_iter(key_params(key)), |r| r.get(0)).map_err(why)?;
            if found {
                written(conn, |c| drop_page(c, key).and_then(|()| queue(c, key, now)))?;
            }
            return Ok(json!(found));
        }
        "drop_report" => return drop_report(conn, shifts.first().ok_or("直が決まっていません")?).map(|gone| json!(gone)),
        "refresh" => {
            let fill = Fill::read(&given["fill"]);
            return shifts.iter().map(|k| refresh(&store, k, &fill, now).map(|made| json!(made))).collect::<Done<J>>();
        }
        // 共有へ送れた印。控えへ写す待ちは、入れられなくても送れたことは変わらない
        "synced" => {
            let key = pages.first().ok_or("ページが決まっていません")?;
            one(&format!("UPDATE daily_header SET dirty=0, synced_at=?, synced_hash=content_hash WHERE {THE_PAGE}"), &[&[at][..], &key_params(key)].concat())?;
            let _ = written(conn, |c| queue(c, key, now));
        }
        "report_synced" => {
            one("UPDATE packing_report SET dirty=0, synced_at=?, synced_hash=content_hash WHERE work_date=? AND line_name=? AND shift=?", &[at, get("date"), get("line"), get("shift")])?;
        }
        "removal" => insert_rows(conn, "INSERT OR REPLACE", "page_removal", &REMOVAL, rows)?,
        "removal_state" => {
            let done = if given["state"] == "done" { at } else { Value::Text(String::new()) };
            each("UPDATE page_removal SET shared=?, shared_at=?, shared_detail=? WHERE id=?", &ids().map(|id| vec![get("state"), done.clone(), get("detail"), id]).collect::<Vec<_>>())?;
        }
        "history" => insert_rows(conn, "INSERT OR IGNORE", "push_history", &HISTORY.map(|(name, _)| name), rows)?,
        "history_shared" => each("UPDATE push_history SET shared=1 WHERE id=?", &ids().map(|id| vec![id]).collect::<Vec<_>>())?,
        "queue" => queue_all(conn, &pages, now)?,
        "unqueue" => written(conn, |c| pages.iter().try_for_each(|k| unqueue(c, k, None)))?,
        "time_queue" => each("INSERT OR IGNORE INTO standard_time_pending (work_date, line, shift, queued_at) VALUES (?, ?, ?, ?)", &shifts.iter().map(|k| vec![t(&k.0), t(&k.1), t(&k.2), at.clone()]).collect::<Vec<_>>())?,
        "time_unqueue" => each("DELETE FROM standard_time_pending WHERE work_date=? AND line=? AND shift=?", &shifts.iter().map(|k| vec![t(&k.0), t(&k.1), t(&k.2)]).collect::<Vec<_>>())?,
        "log" => {
            one("INSERT INTO sync_log (direction, table_name, status, detail, created_at) VALUES (?, ?, ?, ?, ?)", &[get("direction"), get("table"), get("status"), get("detail"), at])?;
        }
        "shift_rows" => shift_rows(conn, rows, &at)?,
        "closed" => {
            one("INSERT INTO print_status (shift_name, print_date, line, printed_at) VALUES (?, ?, ?, ?) ON CONFLICT(shift_name, print_date, line) DO UPDATE SET printed_at=excluded.printed_at", &[get("shift"), get("date"), get("line"), at])?;
        }
        "handover" => {
            one("INSERT INTO shift_handover (report_date, line, shift, taken_by, taken_at, findings) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(report_date, line, shift) DO UPDATE SET taken_by=excluded.taken_by, taken_at=excluded.taken_at, findings=excluded.findings",
                &[get("date"), get("line"), get("shift"), get("taken_by"), at, get("findings")])?;
        }
        "backfill" => {
            one("INSERT INTO backfill (report_date, line, shift, page, opened_at, terminal, note) VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(report_date, line, shift, page) DO UPDATE SET opened_at=excluded.opened_at, terminal=excluded.terminal, note=excluded.note",
                &[get("date"), get("line"), get("shift"), get("page"), at, get("terminal"), get("note")])?;
        }
        "owe" => written(conn, |c| {
            c.execute_batch(OWED)?;
            c.execute("INSERT OR REPLACE INTO csv_owed (report_date, line, at, error) VALUES (?,?,?,?)", params![get("date"), get("line"), at, get("error")])
        }).map(|_| ())?,
        "paid" => written(conn, |c| {
            c.execute_batch(OWED)?;
            c.execute("DELETE FROM csv_owed WHERE report_date=? AND line=?", params![get("date"), get("line")])
        }).map(|_| ())?,
        other => return Err(format!("知らない書き込みです: {other}")),
    }
    Ok(J::Null)
}

fn t(v: &str) -> Value {
    Value::Text(v.into())
}

/// 控えへ写す待ちから外す。`stamp` があれば、その印のままのときだけ(写しているあいだに打ち直した分は残す)
pub fn unqueue(conn: &Connection, key: &PageKey, stamp: Option<&str>) -> Sql<()> {
    let (mut given, mut sql) = (key_params(key).to_vec(), format!("DELETE FROM backup_pending WHERE {THE_PAGE}"));
    if let Some(stamp) = stamp {
        given.push(t(stamp));
        sql += " AND queued_at=?";
    }
    conn.prepare_cached(&sql)?.execute(params_from_iter(given)).map(|_| ())
}

pub fn replace_shift_rows(store: &Store, rows: &[J], now: NaiveDateTime) -> Done<()> {
    shift_rows(store.conn(), rows, &Value::Text(iso(now)))
}

/// 手元の時間用を、渡された行のとおりに(無くなった直は消す)
fn shift_rows(conn: &Connection, rows: &[J], at: &Value) -> Done<()> {
    if rows.is_empty() {
        return Ok(());
    }
    written(conn, |c| {
        for row in rows {
            c.execute("INSERT INTO shift_config (shift_key, start_time, end_time, updated_at, target_lines, early_min, overtime_min) VALUES (?, ?, ?, ?, ?, ?, ?) \
                       ON CONFLICT(shift_key) DO UPDATE SET start_time=excluded.start_time, end_time=excluded.end_time, updated_at=excluded.updated_at, target_lines=excluded.target_lines, early_min=excluded.early_min, overtime_min=excluded.overtime_min",
                      params_from_iter([cell(&row["key"]), cell(&row["start"]), cell(&row["end"]), at.clone(), cell(&row["lines"]), cell(&row["early"]), cell(&row["overtime"])]))?;
        }
        let marks = vec!["?"; rows.len()].join(", ");
        c.execute(&format!("DELETE FROM shift_config WHERE shift_key NOT IN ({marks})"), params_from_iter(rows.iter().map(|r| cell(&r["key"]))))
    }).map(|_| ())
}
