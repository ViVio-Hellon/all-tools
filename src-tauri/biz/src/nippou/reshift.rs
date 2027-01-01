//! 前の版の取り込みで2直に入ってしまった3直の行を、3直へ戻す。元: `services/reshift.py`

use std::collections::{BTreeSet, HashSet};

use nippou_core::sheet::{minutes, tail_for_next};
use serde_json::{json, Value as J};

use super::desk::Desk;
use super::entry::checks::{Page, Row, CELLS};
use super::lots::day_of;
use super::store::{Done, Key, Store};
use super::take::{shift_starts, Written};
use crate::log;
use crate::pynum::strip;

const NAME: &str = "nippou.services.reshift";
const SECOND: &str = "2直";
const THIRD: &str = "3直";
/// 1ページの行数
const ROWS: usize = 12;

/// 直す1日ぶん
pub(super) struct Fix {
    date: String,
    line: String,
    pub rows: Vec<String>,
    third_existed: bool,
}

impl Fix {
    pub fn json(&self) -> J {
        json!({"report_date": self.date, "line": self.line, "rows": self.rows, "third_existed": self.third_existed})
    }
}

fn start(row: &Row) -> Option<i64> {
    minutes(row.get("KZ"), row.get("KH"))
}

fn rows_of(pages: &[Page]) -> Vec<&Row> {
    pages.iter().flat_map(|p| &p.rows).collect()
}

/// 2直のうち、3直の行
fn late<'a>(second: &[&'a Row], third: &[&Row], (own, boundary): (i64, i64)) -> Vec<&'a Row> {
    let filled: Vec<&Row> = second.iter().copied().filter(|r| start(r).is_some() || !strip(r.get("LOT")).is_empty()).collect();
    let clocks: Vec<_> = filled.iter().map(|r| (start(r), minutes(r.get("SZ"), r.get("SH")))).collect();
    let next = third.iter().find(|r| start(r).is_some()).map(|r| (start(r), r.get("LOT")));
    tail_for_next(&clocks, next, own, boundary).into_iter().map(|i| filled[i]).collect()
}

fn place(row: &Row) -> (i64, i64) {
    (row.page, row.row_no)
}

/// 3直へ移す行と同じ中身で、2直に残っている行
fn copies<'a>(second: &[&'a Row], late: &[&Row]) -> Vec<&'a Row> {
    let content = |r: &Row| CELLS.map(|n| r.get(n).to_string());
    let (wanted, moved): (HashSet<_>, HashSet<_>) = (late.iter().map(|r| content(r)).collect(), late.iter().map(|r| place(r)).collect());
    second.iter().copied().filter(|r| !moved.contains(&place(r)) && wanted.contains(&content(r))).collect()
}

fn describe(r: &Row) -> String {
    let g = |n: &str| r.get(n);
    let count = if g("CON").is_empty() { String::new() } else { format!(" {}枚", g("CON")) };
    let stop = if g("S").is_empty() || !g("LOT").is_empty() { String::new() } else { format!(" 停止{} {}分", g("S"), g("TH")) };
    let lot = if g("LOT").is_empty() { "(ロット空欄)" } else { g("LOT") };
    format!("2直 {}ページ {}行目 {lot} {}:{:0>2}〜{}:{:0>2}{count}{stop}", r.page, r.row_no, g("KZ"), g("KH"), g("SZ"), g("SH"))
}

fn bounds(store: &Store) -> (i64, i64) {
    let starts = shift_starts(store).0;
    (starts[1].into(), starts[2].into())
}

fn key(date: &str, line: &str, shift: &str) -> Key {
    (date.into(), line.into(), shift.into())
}

/// 直す日の一覧。`skip` の日は見ない
pub(super) fn plan(store: &Store, skip: &str) -> Done<Vec<Fix>> {
    let bounds = bounds(store);
    let days: BTreeSet<(String, String)> = store.all_heads()?.into_iter().filter(|h| h.0 .2 == SECOND && h.0 .0 != skip).map(|h| (h.0 .0, h.0 .1)).collect();
    let mut out = Vec::new();
    for (date, line) in days {
        let (second, third) = (store.entry_pages(&key(&date, &line, SECOND))?, store.entry_pages(&key(&date, &line, THIRD))?);
        let all = rows_of(&second);
        let moved = late(&all, &rows_of(&third), bounds);
        if moved.is_empty() {
            continue;
        }
        let same = copies(&all, &moved);
        let rows = moved.iter().map(|r| describe(r)).chain(same.iter().map(|r| describe(r) + "(同じ行の重なり。消します)")).collect();
        out.push(Fix { rows, third_existed: !third.is_empty(), date, line });
    }
    out.sort_by_cached_key(|f| (day_of(&f.date).map_or_else(|| f.date.clone(), |d| d.to_string()), f.line.clone()));
    Ok(out)
}

/// 直した結果
#[derive(Default)]
struct Outcome {
    days: usize,
    rows: usize,
    failed: Vec<J>,
    csv_failed: Vec<String>,
}

impl Outcome {
    fn json(&self) -> J {
        let mut text = if self.days == 0 { "戻すものはありませんでした".to_string() } else { format!("{}日ぶん {}行を3直へ戻しました(集計とCSVも作り直しました)", self.days, self.rows) };
        if self.days > 0 && !self.failed.is_empty() {
            text += &format!("。ただし {}日は戻せませんでした", self.failed.len());
        }
        if self.days > 0 && !self.csv_failed.is_empty() {
            text += &format!("。{}日ぶんの集計CSVは出せませんでした(日報は直っています)", self.csv_failed.len());
        }
        json!({"days": self.days, "rows": self.rows, "message": text, "failed": self.failed, "csv_failed": self.csv_failed})
    }
}

impl Desk {
    /// 直のページを、`rows` を頭から詰めた形に書き直す
    fn rewrite(&self, store: &Store, key: &Key, head: &[String], test: bool, rows: &[Row], synced: bool) -> Done<()> {
        let had = store.page_numbers(key)?;
        let test = if had.is_empty() { test } else { store.test_marks(key)?.contains(&true) };
        let at = |page: i64| (key.0.clone(), key.1.clone(), key.2.clone(), page);
        for page in had {
            self.delete_page(&at(page))?;
        }
        for (page, some) in (1..).zip(rows.chunks(ROWS)) {
            let rows = (1..).zip(some).map(|(row_no, r)| Row { page, row_no, cells: r.cells.clone() }).collect();
            self.save_sheet(&at(page), &Page { page, head: head.to_vec(), rows }, Some(test), false)?;
            if synced {
                self.mark_synced(&[at(page)])?;
            }
        }
        Ok(())
    }

    /// 1日ぶんを直す。返すのは、移した行の数と、共有へ送り終えていたか
    fn reshift_day(&self, store: &Store, date: &str, line: &str) -> Done<Option<(usize, bool)>> {
        let (two, three) = (key(date, line, SECOND), key(date, line, THIRD));
        let (second, third) = (store.entry_pages(&two)?, store.entry_pages(&three)?);
        let (all, after) = (rows_of(&second), rows_of(&third));
        let moved = late(&all, &after, bounds(store));
        if moved.is_empty() {
            return Ok(None);
        }
        let gone: HashSet<_> = moved.iter().chain(&copies(&all, &moved)).map(|r| place(r)).collect();
        let keep: Vec<Row> = all.iter().filter(|r| !gone.contains(&place(r))).map(|r| (*r).clone()).collect();
        let rows3: Vec<Row> = moved.iter().chain(&after).map(|r| (*r).clone()).collect();
        let waiting = store.unsent_pages()?;
        let sent = |k: &Key| !waiting.iter().any(|p| (&p.0, &p.1, &p.2) == (&k.0, &k.1, &k.2));
        let (synced2, synced3) = (sent(&two), sent(if third.is_empty() { &two } else { &three }));
        let test = store.test_marks(&two)?.first().copied().unwrap_or_default();
        let head2 = second[0].head.clone();
        let head3 = third.first().map_or_else(|| (0..head2.len()).map(|i| if i == 1 { head2[1].clone() } else { String::new() }).collect(), |p| p.head.clone());
        self.rewrite(store, &two, &head2, test, &keep, synced2)?;
        self.rewrite(store, &three, &head3, test, &rows3, synced3)?;
        for k in [&two, &three] {
            if let Err(e) = self.refresh_shift(k) {
                log::error(NAME, &format!("戻したあとの集計を作れませんでした: {date} {line} {}\n{e}", k.2));
            }
        }
        Ok(Some((moved.len(), synced2 && synced3)))
    }

    pub(super) fn reshift(&self, skip: &str) -> Done<J> {
        let (store, mut out) = (self.store()?, Outcome::default());
        let (mut touched, mut settled) = (Vec::new(), Vec::new());
        for Fix { date, line, .. } in plan(&store, skip)? {
            match self.reshift_day(&store, &date, &line) {
                Ok(None) => {}
                Ok(Some((rows, sent))) => {
                    out.days += 1;
                    out.rows += rows;
                    log::info(NAME, &format!("3直へ戻しました: {date} {line} {rows}行"));
                    if sent {
                        settled.push((date.clone(), line.clone()));
                    }
                    touched.push((date, line));
                }
                Err(e) => {
                    log::error(NAME, &format!("3直へ戻せませんでした: {date} {line}\n{e}"));
                    out.failed.push(json!({"day": format!("{date} {line}"), "error": e}));
                }
            }
        }
        let (own, others): (Vec<_>, Vec<_>) = touched.into_iter().partition(|d| self.refusal(&d.1).is_empty());
        settled.retain(|d| !others.contains(d));
        for (date, line) in &others {
            log::info(NAME, &format!("3直へ戻した {date} {line} の集計CSVはこの端末では書きません(ほかのライン)"));
        }
        if !own.is_empty() {
            let mut made = Written::default();
            self.put_days(&mut made, &own);
            if !settled.is_empty() {
                self.put_copies(&mut made, &settled);
            }
            out.csv_failed = made.failed.into_iter().map(|f| f.0).collect();
        }
        Ok(out.json())
    }
}
