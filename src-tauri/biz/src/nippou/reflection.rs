//! 集計CSV に、その直の中身が入っているか。元: `services/csv_reflection.py`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nippou_core::csv::{aggregate, detail};
use nippou_core::day::DaySummary;
use serde_json::{json, Value as J};

use super::backup::stamp;
use super::daily;
use super::desk::{is_shared, real_path, Desk};
use super::lots::day_of;
use super::store::{columns, why, Done, Key, PageKey, Store};
use super::summary::from_chrono;
use crate::access_bridge::csv_rows;
use crate::connection::{connect_readonly, file_state};
use crate::log;
use crate::pyjson_read::{decode, without_bom};
use crate::pynum::{py_int, strip};
use crate::pyos;
use crate::pypath::path_text;

const NAME: &str = "nippou.services.csv_reflection";
/// 比べない列(ほかの直の中身で決まる)
const SKIP: &str = "係数処理ﾛｯﾄ数";
const MAX_DIFFS: usize = 5;

/// CSV の1行(見出し → 字)
type Row = HashMap<String, String>;
/// 読んだ CSV(同じファイルを2度読まない)
pub type Seen = HashMap<PathBuf, Vec<Row>>;

struct Check {
    state: &'static str,
    text: String,
    diffs: Vec<String>,
}

fn told(state: &'static str, text: impl Into<String>) -> Check {
    Check { state, text: text.into(), diffs: vec![] }
}

/// 見出しと行
fn table(text: &str) -> (Vec<String>, Vec<Row>) {
    let mut all = csv_rows(text).into_iter().filter(|r| !r.is_empty());
    let heads = all.next().unwrap_or_default();
    let rows = all.map(|r| heads.iter().enumerate().map(|(i, h)| (h.clone(), r.get(i).map_or_else(String::new, |v| strip(v).into()))).collect()).collect();
    (heads, rows)
}

fn read<'a>(path: &Path, seen: &'a mut Seen) -> Done<&'a [Row]> {
    if !seen.contains_key(path) {
        let bytes = std::fs::read(path).map_err(|e| pyos::open_text(&e, path))?;
        seen.insert(path.into(), table(without_bom(decode(&bytes)?)).1);
    }
    Ok(&seen[path])
}

fn cell<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get(name).map_or("", String::as_str)
}
fn place(row: &Row) -> String {
    let at = |name: &str| row.get(name).map_or("?", String::as_str).to_string();
    format!("{}ページ {}行目", at("ページ"), at("行"))
}
/// 同じ行どうしの、違う欄
fn apart<'a>(heads: &'a [String], mine: &'a Row, theirs: &'a Row, name: &'a str) -> impl Iterator<Item = String> + 'a {
    heads.iter().filter(|c| *c != SKIP && cell(mine, c) != cell(theirs, c)).map(move |c| format!("{name} {c}: 集計CSV「{}」・このPC「{}」", cell(theirs, c), cell(mine, c)))
}

/// 明細を、ページと行でそろえて比べる
fn details(heads: &[String], mine: &[Row], theirs: &[Row]) -> Vec<String> {
    let key = |r: &Row| (cell(r, "ページ").to_string(), cell(r, "行").to_string());
    let (want, got): (HashMap<_, _>, HashMap<_, _>) = (mine.iter().map(|r| (key(r), r)).collect(), theirs.iter().map(|r| (key(r), r)).collect());
    let number = |t: &str| py_int(t).unwrap_or(0);
    let mut keys: Vec<_> = want.keys().chain(got.keys().filter(|k| !want.contains_key(k))).collect();
    keys.sort_by_key(|k| (number(&k.0), number(&k.1), (*k).clone()));
    keys.into_iter().flat_map(|k| match (want.get(k), got.get(k)) {
        (None, Some(b)) => vec![format!("{}: 集計CSVにあるが、このPCには無い行", place(b))],
        (Some(a), None) => vec![format!("{}: 集計CSVに無い", place(a))],
        (Some(a), Some(b)) => apart(heads, a, b, &place(a)).collect(),
        (None, None) => vec![],
    }).collect()
}

fn totals(heads: &[String], mine: &[Row], theirs: &[Row]) -> Vec<String> {
    if mine.len() != theirs.len() {
        return vec![format!("集計の行: 集計CSV {}行・このPC {}行", theirs.len(), mine.len())];
    }
    mine.iter().zip(theirs).flat_map(|(a, b)| apart(heads, a, b, "集計").collect::<Vec<_>>()).collect()
}

impl Desk {
    /// 読む出力先と、読めないわけ
    fn where_to_read(&self, line: &str) -> (PathBuf, String) {
        let own = self.conf.report_dir();
        if self.refusal(line).is_empty() {
            return (own, String::new());
        }
        let Some((at, pc)) = self.output_dir_of(line) else {
            let why = if is_shared(&real_path(&own)) { String::new() } else {
                format!("{line} のPCが集計CSVをどこへ書いているか、まだ分かりません({line} のPCを新しい版にして、1度保存(確定)すると分かります)。このPCの出力先は共有のフォルダではないので、読んで比べません")
            };
            return (own, why);
        };
        let there = PathBuf::from(path_text(&at));
        let why = if !is_shared(&at) && (pc.is_empty() || pc != self.pc) {
            let name = if pc.is_empty() { String::new() } else { format!("({pc})") };
            format!("{line} のPC{name}は集計CSVを、そのPCの中({})に出しています。このPCからそこを読めません(共有のフォルダにするには、{line} のPCの設定で集計CSVの出力先を共有のフォルダにしてください)", there.display())
        } else if there.is_dir() {
            String::new()
        } else {
            format!("{line} のPCは集計CSVを {} に出しています。このPCからそこを読めません(このPCから届くか確かめてください)", there.display())
        };
        (there, why)
    }

    /// まだ入っていないわけ。分からなければ空
    fn why_not_yet(&self, store: &Store, (date, line, shift): &Key) -> Done<String> {
        if self.refusal(line).is_empty() {
            return Ok(store.owed().unwrap_or_default().iter().find(|o| &o[0] == date && &o[1] == line).map_or_else(String::new, |o| format!("このPCで集計CSVを書けていません(1分ごとに書き直します): {}", o[3])));
        }
        let of = |page: i64| -> PageKey { (date.clone(), line.clone(), shift.clone(), page) };
        let mut keys: Vec<PageKey> = store.page_numbers(&(date.clone(), line.clone(), shift.clone()))?.into_iter().map(of).collect();
        if keys.is_empty() {
            return Ok(String::new());
        }
        let waiting = store.backup_waiting()?;
        if keys.iter().any(|k| waiting.contains(k)) {
            return Ok("このPCの直しが、まだ控えに届いていません(1分ごとに写し直します。控えの置き場所に届くか、設定・管理者の「控え」で確かめてください)".into());
        }
        let mut look = || -> Done<Option<String>> {
            let path = self.backup_path(line);
            if !file_state(&path).map_err(|e| e.to_string())? {
                return Ok(Some(format!("{line} の控えがありません")));
            }
            let there = connect_readonly(&path, Duration::from_secs(10)).map_err(|e| e.to_string())?;
            let pages: Vec<i64> = there.prepare("SELECT page FROM daily_header WHERE report_date=? AND line=? AND shift=?").map_err(why)?.query_map([date, line, shift], |r| r.get(0)).map_err(why)?.collect::<Result<_, _>>().map_err(why)?;
            keys.extend(pages.into_iter().map(of));
            keys.sort();
            keys.dedup();
            let owned = columns(&there, "daily_header").map_err(why)?.iter().any(|c| c == "saved_pc");
            for key in &keys {
                let (theirs, mine) = (stamp(&there, key).map_err(why)?, stamp(store.conn(), key).map_err(why)?);
                if theirs.as_ref().zip(mine.as_ref()).is_some_and(|(t, m)| t.1 == m.1) {
                    continue;
                }
                let at = theirs.map_or_else(String::new, |t| t.0);
                let pc: String = if !owned || at.is_empty() { String::new() } else {
                    there.query_row("SELECT COALESCE(saved_pc, '') FROM daily_header WHERE report_date=? AND line=? AND shift=? AND page=?", rusqlite::params![key.0, key.1, key.2, key.3], |r| r.get(0)).map_err(why)?
                };
                let (who, c) = (if pc.is_empty() { String::new() } else { format!("{pc} が ") }, at.chars().collect::<Vec<_>>());
                let when = if c.len() >= 16 { format!("{} に", c[5..16].iter().collect::<String>().replace('T', " ")) } else { String::new() };
                return Ok(Some(format!("控えの中身が、このPCの直しと違います(控えは {who}{when}保存したもの)。このPCの直しが、そのあとの保存で置き換えられたかもしれません。「ほかのPCの日報」で控えの中身を見て確かめてください")));
            }
            Ok(None)
        };
        Ok(match look() {
            Err(_) => String::new(),
            Ok(Some(text)) => text,
            Ok(None) => format!("控えには届いています。{line} のPCが受け取って書き直すのを待っています({line} のPCが動いていれば5分以内・止まっていれば次に起動したとき)"),
        })
    }

    /// あるはずの中身(集計・明細)。書くのと同じ作り方の CSV を、読み直したもの
    fn expected(&self, key: &Key) -> Done<[(Vec<String>, Vec<Row>); 2]> {
        let (date, line, shift) = key;
        self.refresh_shift(key)?;
        let mut shifts = vec![];
        let day = day_of(date);
        if let Some(d) = day {
            self.fill_missing(d, d, Some(line))?;
            shifts = self.store()?.reports_between(from_chrono(d), from_chrono(d), line)?.into_iter().map(|r| r.1).filter(|s| s.shift == *shift).collect();
        }
        let of = DaySummary { date: from_chrono(day.unwrap_or_default()), line: line.clone(), shifts, excluded_pages: 0 };
        Ok([aggregate(&of), detail(&of)].map(|b| table(without_bom(&String::from_utf8_lossy(&b)))))
    }

    fn reflected(&self, store: &Store, key: &Key, seen: &mut Seen) -> Done<(Check, String)> {
        let (date, line, shift) = key;
        let (base, unreadable) = self.where_to_read(line);
        let spots = daily::spots(&base, date, line);
        let paths = [spots.aggregate, spots.detail];
        let folder = paths[0].parent().unwrap_or(&base).display().to_string();
        if store.test_marks(key)?.contains(&true) {
            return Ok((told("test", "テストの直なので集計CSVに出しません"), folder));
        }
        if !unreadable.is_empty() {
            return Ok((told("unreadable", unreadable), folder));
        }
        let [(sum_heads, sums), (row_heads, rows)] = self.expected(key)?;
        if let Some(missing) = paths.iter().find(|p| !p.exists()) {
            if sums.is_empty() && rows.is_empty() {
                return Ok((told("empty", "打った行が無い直です(集計CSVに出る行がありません)"), folder));
            }
            let why = self.why_not_yet(store, key)?;
            let text = if why.is_empty() { "まだです".into() } else { format!("まだです: {why}") };
            return Ok((Check { state: "no_csv", text, diffs: vec![format!("集計CSVがまだありません: {}", pyos::file_name(missing))] }, folder));
        }
        let mut of = |path: &Path| -> Done<Vec<Row>> {
            Ok(read(path, seen)?.iter().filter(|r| cell(r, "日付") == date && cell(r, "ライン") == line && cell(r, "直") == shift).cloned().collect())
        };
        let (found_rows, found_sums) = match of(&paths[1]).and_then(|r| Ok((r, of(&paths[0])?))) {
            Ok(both) => both,
            Err(why) => return Ok((told("unreadable", format!("集計CSVを読めません: {why}")), folder)),
        };
        let mut diffs = details(&row_heads, &rows, &found_rows);
        diffs.extend(totals(&sum_heads, &sums, &found_sums));
        if diffs.is_empty() {
            return Ok((told("done", "入っています"), folder));
        }
        let (count, why) = (diffs.len(), self.why_not_yet(store, key)?);
        if count > MAX_DIFFS {
            diffs.truncate(MAX_DIFFS);
            diffs.push(format!("ほか {}件", count - MAX_DIFFS));
        }
        let why = if why.is_empty() { why } else { format!(": {why}") };
        Ok((Check { state: "not_yet", text: format!("まだです(違うところ {count}件){why}"), diffs }, folder))
    }

    pub fn csv_reflection(&self, store: &Store, keys: &[Key]) -> Vec<J> {
        let mut seen = Seen::new();
        keys.iter().map(|key| {
            let (c, folder) = self.reflected(store, key, &mut seen).unwrap_or_else(|e| {
                log::error(NAME, &format!("集計CSVと比べられませんでした {}/{}/{}\n{e}", key.0, key.1, key.2));
                (told("unreadable", format!("比べられませんでした: {e}")), String::new())
            });
            json!({"report_date": key.0, "line": key.1, "shift": key.2, "state": c.state, "text": c.text, "diffs": c.diffs, "folder": folder, "done": c.state == "done"})
        }).collect()
    }
}
