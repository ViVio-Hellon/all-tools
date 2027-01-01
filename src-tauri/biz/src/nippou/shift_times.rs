//! 直の時間を、マスタの「時間用」から手元へ写す(元: `services/shift_times.py` と `logic/shift_rows.py` の読む所)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::hand;
use super::shift::{shift_name, ShiftRow, BASE};
use super::store::{Done, Store};
use crate::access_bridge::{import_table, Runner, TextRow};
use crate::log;
use crate::pynum::{py_float, strip};
use crate::pystr::nfkc;
use crate::source_db::Copier;

const NAME: &str = "nippou.services.shift_times";
pub const TABLE: &str = "時間用";
/// 読めなかったマスタを、変わらないまま読み直すまで・変わったかを見る間隔(秒)
const RETRY_FAILED: f64 = 300.0;
const CHECK_EVERY: f64 = 30.0;

/// 直の鍵(ライン付きは `鍵@ライン`)・始まり・終わり
pub type Times = Vec<(String, String, String)>;
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn norm(text: &str) -> String {
    strip(&nfkc(text)).into()
}

/// 分の欄。空は0、読めなければ `None`
pub fn minutes_of(text: &str) -> Option<i64> {
    let value = norm(text);
    if value.is_empty() {
        return Some(0);
    }
    let value = value.strip_suffix('分').map_or(value.as_str(), strip);
    py_float(value).filter(|n| (0.0..=1440.0).contains(n) && n.fract() == 0.0).map(|n| n as i64)
}
fn minutes(text: &str) -> i64 {
    minutes_of(text).unwrap_or(0)
}

/// 「時間用」の表の行を読む
pub fn from_table(rows: &[TextRow]) -> Vec<ShiftRow> {
    rows.iter().filter_map(|row| {
        let get = |name: &str| row.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v.as_str());
        let pick = |names: [&str; 3]| names.into_iter().map(get).find(|t| !norm(t).is_empty()).unwrap_or("");
        let key = norm(get("直"));
        let key = key.strip_suffix('直').filter(|k| !k.is_empty()).unwrap_or(&key);
        (!key.is_empty()).then(|| ShiftRow { early: minutes(pick(["早出", "早出(分)", "早出（分）"])), overtime: minutes(pick(["残業", "残業(分)", "残業（分）"])), key: key.into(), ..ShiftRow::new("", &norm(get("開始")), &norm(get("終了")), get("対象ライン")) })
    }).collect()
}

fn put(times: &mut Times, key: String, row: &ShiftRow) {
    let new = (key, row.start.clone(), row.end.clone());
    match times.iter_mut().find(|t| t.0 == new.0) {
        Some(old) => *old = new,
        None => times.push(new),
    }
}

/// `1直 07:00〜15:00 / …`
pub fn describe(times: &Times) -> String {
    let base = |key: &str| BASE.iter().position(|b| b.0 == key);
    let mut sorted: Vec<_> = times.iter().collect();
    sorted.sort_by(|a, b| (base(&a.0).unwrap_or(BASE.len()), &a.0).cmp(&(base(&b.0).unwrap_or(BASE.len()), &b.0)));
    let or = |t: &str| if t.is_empty() { "(空)".to_string() } else { t.into() };
    sorted.iter().map(|(key, start, end)| {
        let name = match key.split_once('@') {
            Some((head, lines)) if !lines.is_empty() => format!("{}({lines})", shift_name(head)),
            _ => shift_name(key),
        };
        format!("{name} {}〜{}", or(start), or(end))
    }).collect::<Vec<_>>().join(" / ")
}

#[derive(Default)]
struct Seen {
    read: HashMap<PathBuf, Stamp>,
    failed: HashMap<PathBuf, (Stamp, f64)>,
    last: Option<f64>,
}

/// いつ何を読んだか
#[derive(Default)]
pub struct ShiftTimes(Mutex<Seen>);

impl ShiftTimes {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// マスタが変わっていたら読み直す。`now` は動き始めてからの秒、`at` はいまの時刻
    pub fn refresh_if_changed(&self, conf: &Conf, copier: &Copier, store: &Store, now: f64, at: NaiveDateTime) -> Done<Option<Times>> {
        let path = conf.transmission();
        let found = {
            let mut seen = self.seen();
            if seen.last.is_some_and(|last| now - last < CHECK_EVERY) {
                return Ok(None);
            }
            seen.last = Some(now);
            stamp(&path).filter(|s| seen.read.get(&path) != Some(s) && !seen.failed.get(&path).is_some_and(|(f, at)| f == s && now - at < RETRY_FAILED))
        };
        let Some(found) = found else { return Ok(None) };
        let times = self.reload(conf, copier, store, at)?;
        match &times {
            None => {
                self.seen().failed.insert(path, (found, now));
            }
            Some(times) => {
                self.seen().failed.remove(&path);
                log::info(NAME, &format!("マスタの時間用が変わっていたので読み直しました: {}", describe(times)));
            }
        }
        Ok(times)
    }

    /// 読み直して、手元へ写す。読めなければ `None`(手元はそのまま)
    pub fn reload(&self, conf: &Conf, copier: &Copier, store: &Store, at: NaiveDateTime) -> Done<Option<Times>> {
        let path = conf.transmission();
        let before = stamp(&path);
        let rows = import_table(copier, &Runner::default(), &path, TABLE, "", false).map(|r| from_table(&r)).unwrap_or_default();
        if rows.is_empty() {
            log::warn(NAME, &format!("直の時間をマスタから読めませんでした: {}", path.display()));
            return Ok(None);
        }
        let given: Vec<J> = rows.iter().map(|r| json!({"key": r.stored_key(), "start": r.start, "end": r.end, "lines": r.lines.join("、"), "early": r.early, "overtime": r.overtime})).collect();
        hand::replace_shift_rows(store, &given, at)?;
        let mut times = Times::new();
        for (row, key) in rows.iter().filter(|r| r.lines.is_empty()).map(|r| (r, r.key.clone())).chain(rows.iter().filter(|r| !r.lines.is_empty()).map(|r| (r, r.stored_key()))) {
            put(&mut times, key, row);
        }
        if let Some(s) = before {
            self.seen().read.insert(path, s);
        }
        log::info(NAME, &format!("直の時間をマスタから写しました: {}件", times.len()));
        Ok(Some(times))
    }
}
