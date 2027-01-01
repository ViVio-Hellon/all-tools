//! だれが看板を開いているか(元: `kanban/presence.py`)。共有DB の `Form状態管理` に名乗る

use chrono::{NaiveDateTime, TimeDelta};
use serde_json::{json, Value as J};

use super::desk::{SITE, VIEW, WAREHOUSE};
use super::lines::{display_name, COL_KEY};
use super::models::parse_datetime;
use super::shared::{ident, SharedDb};
use super::store::{Done, Store};
use super::sync::{STATE_COLUMNS_META, TABLE_STATE};
use super::NAME;
use crate::log;
use crate::pynum::{strip, Value};

pub const OPEN: &str = "開";
pub const CLOSED: &str = "閉";
/// 倉庫が名乗る名前
const WAREHOUSE_LINE: &str = "倉庫";
/// これだけ打たれていなければ、開いていないとみる
const STALE_SEC: f64 = 600.0;
const COL_LINE: &str = "ライン名";
const COL_AT: &str = "更新日時";
const COL_HOST: &str = "ホスト名";

/// 0 より小さくならない秒
pub fn seconds(delta: TimeDelta) -> f64 {
    (delta.num_microseconds().unwrap_or(i64::MAX) as f64 / 1e6).max(0.0)
}
/// 小数1けたに丸める(Python の `round(x, 1)`)
pub fn tenth(v: f64) -> f64 {
    format!("{v:.1}").parse().unwrap_or(v)
}

/// 名乗る名前。名乗らないなら空
pub fn registered_line(mode: &str, line: &str, view_site: bool) -> String {
    match mode {
        WAREHOUSE => WAREHOUSE_LINE.into(),
        SITE => line.into(),
        VIEW if view_site => line.into(),
        _ => String::new(),
    }
}

/// いま開いているほかの端末
pub fn read(store: &Store, exclude: &str) -> Done<Vec<J>> {
    let now: NaiveDateTime = store.now();
    Ok(store.line_statuses()?.iter().filter_map(|r| {
        let of = |k: &str| r.get(k).text_or_empty();
        let line = of("line");
        if line.is_empty() || line == exclude || strip(&of("remote_status")) != OPEN {
            return None;
        }
        let quiet = parse_datetime(&of("seen_at")).map(|t| seconds(now - t));
        let stale = quiet.is_none_or(|q| q > STALE_SEC);
        Some(json!({"line": line, "label": display_name(&line), "host": of("remote_host"), "stamp": of("remote_stamp"), "live": !stale, "stale": stale, "quiet_sec": tenth(quiet.unwrap_or(0.0))}))
    }).collect())
}

/// 名乗っている1つ
pub struct Beat {
    pub line: String,
    /// この PC の本体の名前(設定の端末名とは別)
    host: String,
    warned: bool,
}
impl Beat {
    pub fn new(line: &str, host: &str) -> Self {
        Self { line: line.into(), host: host.into(), warned: false }
    }

    /// `only_mine` は、ほかの端末が名乗っていれば書かない(閉じるとき)
    pub fn write(&mut self, store: &Store, shared: &SharedDb, status: &str, only_mine: bool) {
        if let Err(why) = self.try_write(store, shared, status, only_mine) {
            // 同じことを2分ごとに書かない
            if self.warned { log::debug(NAME, &why) } else { log::warn(NAME, &why) }
            self.warned = true;
        }
    }
    fn try_write(&mut self, store: &Store, shared: &SharedDb, status: &str, only_mine: bool) -> Result<(), String> {
        let cannot = |e: String| format!("状態を書けませんでした: {e}");
        let raw = store.get_meta(STATE_COLUMNS_META).map_err(|e| cannot(e.to_string()))?;
        let has = |c: &str| raw.is_empty() || raw.split(',').any(|n| n == c);
        let mut sets: Vec<(&str, Value)> = vec![("状態", status.into())];
        if has(COL_AT) {
            sets.push((COL_AT, store.now().format("%Y/%m/%d %H:%M:%S").to_string().into()));
        }
        if has(COL_HOST) {
            sets.push((COL_HOST, self.host.as_str().into()));
        }
        let assigns: Vec<String> = sets.iter().map(|(c, _)| format!("{} = ?", ident(c))).collect();
        let mut sql = format!("UPDATE {} SET {} WHERE {} = ?", ident(TABLE_STATE), assigns.join(", "), ident(COL_LINE));
        let mut params: Vec<Value> = sets.iter().map(|(_, v)| v.clone()).collect();
        params.push(self.line.as_str().into());
        let mine = only_mine && has(COL_HOST);
        if mine {
            sql += &format!(" AND COALESCE(TRIM(CAST({} AS TEXT)), '') IN ('', ?)", ident(COL_HOST));
            params.push(self.host.as_str().into());
        }
        let run = |sql: String, params: Vec<Value>| shared.execute(&[(sql, params)]).map(|mut o| o.remove(0)).map_err(|e| cannot(e.to_string()));
        let done = run(sql, params)?;
        if !done.ok {
            return Err(cannot(done.error));
        }
        if done.affected > 0 {
            self.warned = false;
            return Ok(());
        }
        if mine {
            log::info(NAME, &format!("状態管理の {} はほかの端末が名乗っているので「{status}」にしません", self.line));
            return Ok(());
        }
        // 行が無ければ足す(同時に2台が足しても、1行だけ)
        sets.insert(0, (COL_LINE, self.line.as_str().into()));
        if has(COL_KEY) {
            sets.push((COL_KEY, (store.max_status_sort_order().map_err(|e| cannot(e.to_string()))? + 1).into()));
        }
        let names: Vec<String> = sets.iter().map(|(c, _)| ident(c)).collect();
        let table = ident(TABLE_STATE);
        let sql = format!("INSERT INTO {table} ({}) SELECT {} WHERE NOT EXISTS (SELECT 1 FROM {table} WHERE {} = ?)", names.join(", "), vec!["?"; names.len()].join(", "), ident(COL_LINE));
        let mut params: Vec<Value> = sets.into_iter().map(|(_, v)| v).collect();
        params.push(self.line.as_str().into());
        let done = run(sql, params)?;
        if !done.ok {
            return Err(format!("状態の行を足せませんでした: {}", done.error));
        }
        if done.affected > 0 {
            log::info(NAME, &format!("状態管理に {} の行を足しました", self.line));
        }
        self.warned = false;
        Ok(())
    }
}
