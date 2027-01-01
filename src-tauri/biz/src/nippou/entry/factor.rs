//! 負荷係数とロット数(元: `logic/load_factor.py` `services/load_factor.py`)

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{json, Value as J};

use super::checks::{Page, Row};
use super::number;
use crate::log;
use crate::nippou::hand::{self, HEAD};
use crate::nippou::store::{shift_text, Done, Key, PageKey, Store};
use crate::nippou::lots::day_of;
use crate::nippou::summary::first_file;
use crate::pynum::strip;

const LOG: &str = "nippou.services.load_factor";
/// 前の直を見る枚数
const LOOK_BACK: usize = 3;
const SHIFTS: [(&str, u8); 6] = [("1直", 0), ("日勤", 2), ("4直", 3), ("2直", 4), ("5直", 5), ("3直", 6)];

/// 係数も数えるライン
pub fn counts(line: &str) -> bool {
    ["機側", "NS1"].contains(&line)
}

/// ロット数を数えるライン
pub fn applies(line: &str) -> bool {
    counts(line) || line == "AIM"
}

/// 直の前後。読めない日は、いちばん前
pub fn rank(date: &str, shift: &str) -> (NaiveDate, u8) {
    (day_of(date).unwrap_or(NaiveDate::MIN), SHIFTS.iter().find(|(n, _)| *n == shift).map_or(8, |s| s.1))
}

/// 数え直した結果
#[derive(Default)]
pub struct Applied {
    pub applied: bool,
    pub lots: usize,
    pub coefficient: f64,
    pub cleared: Vec<String>,
    pub pages: usize,
    pub written: usize,
}

/// 1直ぶんを数える。`rows` の係数を書き換える
fn count(rows: &mut [&mut Row], table: &HashMap<String, f64>, before: &BTreeSet<String>, coefficient: bool) -> Applied {
    rows.sort_by_key(|r| (r.page, r.row_no));
    let mut out = Applied { applied: true, ..Applied::default() };
    let mut seen = BTreeSet::new();
    let mut total = Vec::new();
    for row in rows.iter_mut() {
        let lot = row.trim("LOT").to_string();
        let mut keisu = String::new();
        if !lot.is_empty() {
            let factor = table.get(strip(row.get("others1"))).copied().unwrap_or(1.0);
            if before.contains(&lot) {
                out.cleared.push(lot.clone());
            } else if !seen.contains(&lot) {
                keisu = format!("{factor:.1}");
                out.lots += 1;
                total.extend(number(&keisu));
            }
            seen.insert(lot);
        }
        if coefficient {
            row.cells.insert("keisu".into(), keisu);
        }
    }
    if coefficient {
        out.coefficient = total.iter().fold(0.0, |sum, v| sum + v);
    }
    out
}

fn logged<T>(found: Done<T>, text: &str) -> Option<T> {
    found.map_err(|e| log::warn(LOG, &format!("{text}: {e}"))).ok()
}

/// 前の直から続くロット。**控えを読めなければ、数え直さない**
fn previous(store: &Store, (date, line, shift): &Key, backup: Option<&Path>) -> Done<BTreeSet<String>> {
    let here = rank(date, shift);
    let kept = backup.filter(|p| p.exists()).map(Store::look).transpose()?;
    let mut found: Vec<(PageKey, &Store)> = Vec::new();
    for from in std::iter::once(store).chain(&kept) {
        for key in from.entry_keys(line)? {
            if rank(&key.0, &key.2) < here && found.iter().all(|(k, _)| *k != key) {
                found.push((key, from));
            }
        }
    }
    found.sort_by_key(|(k, _)| std::cmp::Reverse((rank(&k.0, &k.2), k.3)));
    let mut lots = BTreeSet::new();
    for (key, from) in found.into_iter().take(LOOK_BACK) {
        let page = from.entry_page(&key)?;
        lots.extend(page.iter().flat_map(|p| &p.rows).map(|r| r.trim("LOT").to_string()).filter(|l| !l.is_empty()));
    }
    Ok(lots)
}

/// その直の係数とロット数を数え直して、変わったページだけ保存する
pub fn recalculate(store: &Store, key: &Key, given: &J, now: NaiveDateTime) -> Done<Applied> {
    let (date, line, shift) = key;
    if !applies(line) {
        return Ok(Applied::default());
    }
    let coefficient = counts(line);
    let problem = given["problem"].as_str().unwrap_or("");
    if !problem.is_empty() && coefficient {
        log::warn(LOG, &format!("用途名負荷係数算出を読めなかったので、係数を計算し直しませんでした(次の保存でやり直します) {date} {line} {shift}: {problem}"));
        return Ok(Applied::default());
    }
    let table: HashMap<String, f64> = given["table"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect();
    let mut pages = store.entry_pages(key)?;
    if pages.is_empty() {
        return Ok(Applied { applied: true, ..Applied::default() });
    }
    let Some(before) = logged(previous(store, key, given["backup"].as_array().filter(|a| !a.is_empty()).map(|_| first_file(&given["backup"]))), &format!("{line} の前の直を控えから読めなかったので、係数を数え直しませんでした {date} {shift}")) else {
        return Ok(Applied::default());
    };
    let kept: Vec<Page> = pages.clone();
    let mut rows: Vec<&mut Row> = pages.iter_mut().flat_map(|p| p.rows.iter_mut()).collect();
    let mut out = count(&mut rows, &table, &before, coefficient);
    out.pages = pages.len();
    let (lots, total) = (out.lots.to_string(), format!("{:.1}", out.coefficient));
    for (page, old) in pages.iter_mut().zip(&kept) {
        let same = page.rows.iter().zip(&old.rows).all(|(a, b)| a.get("keisu") == b.get("keisu"));
        if same && page.head[4] == lots && (!coefficient || page.head[5] == total) {
            continue;
        }
        page.head[4].clone_from(&lots);
        if coefficient {
            page.head[5].clone_from(&total);
        }
        hand::save(store.conn(), &to_save(key, page, given), now)?;
        out.written += 1;
    }
    if out.written > 0 {
        log::info(LOG, &format!("負荷係数を計算し直しました {date} {line} {shift}: {}", message(&out, coefficient)));
    }
    Ok(out)
}

fn message(a: &Applied, coefficient: bool) -> String {
    let mut text = format!("ﾛｯﾄ数 {}", a.lots);
    if coefficient {
        text += &format!(" / 係数Lot数 {:.1}", a.coefficient);
    }
    if !a.cleared.is_empty() {
        text += &format!("(前の直から続き {}件は数えません)", a.cleared.len());
    }
    text
}

/// 数え直した答え([`answer`])を、画面へ渡す形に。数えていなければ `None`
pub fn shown(told: &J) -> Option<J> {
    if told["applied"] != true {
        return None;
    }
    let coefficient = told["counts"] == true;
    let cleared: Vec<String> = told["cleared"].as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect();
    let a = Applied { applied: true, lots: told["lots"].as_u64().unwrap_or(0) as usize, coefficient: told["coefficient"].as_f64().unwrap_or(0.0), cleared, ..Applied::default() };
    Some(json!({"applied": true, "lot_count": a.lots.to_string(), "coefficient": if coefficient { format!("{:.1}", a.coefficient) } else { String::new() }, "cleared_lots": a.cleared, "message": message(&a, coefficient),
        "pages": told["pages"], "written": told["written"]}))
}

/// 手元へ保存する形
pub fn to_save((date, line, shift): &Key, page: &Page, given: &J) -> J {
    let mut head = json!({"report_date": date, "line": line, "shift": shift, "page": page.page});
    for (name, value) in HEAD.iter().zip(&page.head) {
        head[*name] = json!(value);
    }
    let rows: Vec<J> = page.rows.iter().map(|r| {
        let mut out: serde_json::Map<String, J> = r.cells.iter().map(|(k, v)| (k.to_lowercase(), json!(v))).collect();
        out.insert("row_no".into(), json!(r.row_no));
        J::Object(out)
    }).collect();
    json!({"head": head, "rows": rows, "pc": given["pc"], "mode": given["mode"], "test": null})
}

/// 直した直のあとの直。前の直を見る枚数のぶんだけ
fn following(store: &Store, (date, line, shift): &Key) -> Done<Vec<Key>> {
    let here = rank(date, shift);
    let mut later: Vec<(Key, usize)> = Vec::new();
    for (d, l, s, _) in store.entry_keys(line)? {
        if rank(&d, &s) <= here {
            continue;
        }
        match later.iter_mut().find(|(k, _)| k.0 == d && k.2 == s) {
            Some(found) => found.1 += 1,
            None => later.push(((d, l, s), 1)),
        }
    }
    later.sort_by_key(|(k, _)| rank(&k.0, &k.2));
    let mut between = 0;
    Ok(later.into_iter().take_while(|(_, pages)| {
        let near = between < LOOK_BACK;
        between += pages;
        near
    }).map(|(k, _)| k).collect())
}

pub fn answer(store: &Store, key: &Key, given: &J, now: NaiveDateTime) -> Done<J> {
    if given["act"] == "following" {
        let mut changed = Vec::new();
        for next in if applies(&key.1) { following(store, key)? } else { Vec::new() } {
            let Some(done) = logged(recalculate(store, &next, given, now), &format!("あとの直の係数を数え直せませんでした {}", shift_text(&next))) else { continue };
            if done.written > 0 {
                log::info(LOG, &format!("直した直のあとの直の係数を数え直しました {} → {}({}ページ)", shift_text(key), shift_text(&next), done.written));
                changed.push(next);
            }
        }
        return Ok(json!(changed));
    }
    let a = recalculate(store, key, given, now)?;
    Ok(json!({"applied": a.applied, "counts": counts(&key.1) || a.pages == 0, "lots": a.lots, "coefficient": a.coefficient, "cleared": a.cleared, "pages": a.pages, "written": a.written}))
}
