//! この端末の様子を、共有の 端末設定 に残す(元: `calendar_app/terminals.py` のうち、書く側)

use chrono::Local as Clock;
use rusqlite::Connection;

use super::local::Local;
use super::sources::text;
use super::store::{get_meta, now_string, DATETIME};
use crate::calendar_source_db::{connect, quote_identifier, Backups, Source, SourceConnection, BACKUP_MIN_INTERVAL};
use crate::log;
use crate::pynum::{py_int, strip, Value};
use crate::pytime::strptime;
use crate::sqlite_toolkit::Row;

const NAME: &str = "terminals";
const TABLE: &str = "端末設定";
const KEY: &str = "端末キー";
const COLUMNS: [&str; 11] = ["PC名", "ログインID", "ライン", "次のライン", "保存用DBフォルダ", "マスタDBフォルダ", "版", "最終更新", "未送信のまま終了", "予約日時", "予約者"];
/// 変わったら書き直す欄
const WATCHED: [&str; 6] = ["ログインID", "ライン", "保存用DBフォルダ", "マスタDBフォルダ", "版", "未送信のまま終了"];
const INTERVAL_SEC: i64 = 6 * 60 * 60;
const KEEP: usize = 10;

/// 表を作る文(Python の `terminals._CREATE` の写し)
fn create(table: &str) -> String {
    include_str!("terminals.sql").replace(&format!("\"{TABLE}\""), &format!("\"{table}\""))
}

/// 前に終わったとき、送れずに残した数と時刻
fn last_unsent(conn: &Connection) -> String {
    let read = || Some((get_meta(conn, "unsent_at_exit").ok()?, get_meta(conn, "unsent_exit_at").ok()?));
    let Some((count, when)) = read() else {
        return String::new();
    };
    match py_int(&count).filter(|n| *n != 0) {
        None => String::new(),
        Some(n) if when.is_empty() => format!("{n}件"),
        Some(n) => format!("{n}件 ({when})"),
    }
}

fn snapshot(local: &Local, conn: &Connection) -> Vec<(&'static str, Value)> {
    let boot = &local.boot;
    let (values, line) = (local.conf(), local.my_line());
    let or = |key: &str, default: &str| Some(text(&values, key)).filter(|t| !t.is_empty()).unwrap_or(default).to_string();
    let key = if boot.login.is_empty() { boot.pc.clone() } else { format!("{}@{}", boot.login, boot.pc) };
    vec![(KEY, key.into()), ("PC名", boot.pc.as_str().into()), ("ログインID", boot.login.as_str().into()),
         ("ライン", if line.is_empty() { "(未設定)".into() } else { line.into() }),
         ("保存用DBフォルダ", or("保存用DBフォルダ", &boot.places.data_dir).into()),
         ("マスタDBフォルダ", or("マスタDBフォルダ", &boot.places.master_dir).into()),
         ("版", boot.version.as_str().into()), ("最終更新", now_string().into()), ("未送信のまま終了", last_unsent(conn).into())]
}

fn ensure_table(source: &SourceConnection, local: &Local) -> Source<()> {
    if !source.has_table(TABLE)? {
        return source.execute(&create(TABLE), &[]).map(|_| ());
    }
    let present = source.columns(TABLE)?;
    let there = |n: &str| present.iter().any(|p| p == n);
    if !there(KEY) {
        return rekey(source, local, &there);
    }
    for name in COLUMNS.iter().filter(|n| !there(n)) {
        source.execute(&format!("ALTER TABLE {} ADD COLUMN {} TEXT NOT NULL DEFAULT ''", quote_identifier(TABLE)?, quote_identifier(name)?), &[])?;
        log::info(NAME, &format!("端末設定に「{name}」列を足しました"));
    }
    Ok(())
}

/// 前の版の表(鍵が PC名)を、「ログインID@PC名」の鍵で作り直す
fn rekey(source: &SourceConnection, local: &Local, there: &dyn Fn(&str) -> bool) -> Source<()> {
    log::info(NAME, &format!("端末設定の鍵を PC名 から「{KEY}」へ作り直します"));
    if let Some(folder) = local.backup_dir() {
        Backups::default().backup(&source.path, &folder, KEEP, BACKUP_MIN_INTERVAL);
    }
    let run = |sql: String| source.execute(&sql, &[]).map(|_| ());
    let made = format!("{TABLE}_作り直し");
    let names: Vec<String> = COLUMNS.iter().filter(|n| there(n)).map(|n| format!("\"{n}\"")).collect();
    let names = names.join(", ");
    let key = if there("ログインID") {
        "CASE WHEN COALESCE(\"ログインID\", '') = '' THEN \"PC名\" ELSE \"ログインID\" || '@' || \"PC名\" END"
    } else {
        "\"PC名\""
    };
    run(format!("DROP TABLE IF EXISTS \"{made}\""))?;
    run(create(&made))?;
    run(format!("INSERT INTO \"{made}\" (\"{KEY}\", {names}) SELECT {key}, {names} FROM \"{TABLE}\" WHERE COALESCE(\"PC名\", '') <> '' GROUP BY {key}"))?;
    run(format!("DROP TABLE \"{TABLE}\""))?;
    run(format!("ALTER TABLE \"{made}\" RENAME TO \"{TABLE}\""))?;
    log::info(NAME, "端末設定を作り直しました");
    Ok(())
}

fn is_old(now: &Row, new: &[(&str, Value)]) -> bool {
    WATCHED.iter().any(|n| new.iter().any(|(k, v)| k == n && *v != Value::Text(now.get(n).py_str())))
        || strptime(&now.get("最終更新").py_str(), DATETIME)
            .is_none_or(|at| (Clock::now().naive_local() - at).num_milliseconds() >= INTERVAL_SEC * 1000)
}

/// 変わったとき・6時間たったときだけ書く。書いたら true。書けなくても、同期は続ける
pub fn report(source: &SourceConnection, local: &Local, conn: &Connection, force: bool) -> bool {
    let now = snapshot(local, conn);
    let key = now[0].1.clone();
    let found = ensure_table(source, local)
        .and_then(|()| source.query(&format!("SELECT * FROM \"{TABLE}\" WHERE \"{KEY}\" = ?"), std::slice::from_ref(&key)));
    let rows = match found {
        Ok(rows) => rows,
        Err(e) => {
            log::warn(NAME, &format!("端末設定を読めませんでした: {e}"));
            return false;
        }
    };
    let done = match rows.first() {
        Some(row) if !force && !is_old(row, &now) => return false,
        Some(_) => source.update(TABLE, &now[1..], &[(KEY, key.clone())]),
        None => source.insert(TABLE, &now),
    };
    if let Err(e) = done {
        log::warn(NAME, &format!("端末設定を書けませんでした: {e}"));
        return false;
    }
    log::info(NAME, &format!("端末設定を記録しました: {} / ライン={}", key.py_str(), strip(&now[3].1.py_str())));
    true
}

/// いますぐ残す(ラインを変えたときなど)
pub fn publish(local: &Local, conn: &Connection) -> bool {
    let done = local.data_db().and_then(|found| match found {
        None => Ok(false),
        Some(path) => Ok(report(&connect(&path, false)?, local, conn, true)),
    });
    done.unwrap_or_else(|e| {
        log::warn(NAME, &format!("端末設定を記録できませんでした: {e}"));
        false
    })
}
