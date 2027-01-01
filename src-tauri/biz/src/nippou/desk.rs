//! 保存のあとの流れ(元: `services/` の `page_writer` `other_terminal` `local_backup` `day_csv` `second_output` `flash_report` と、`summary` `load_factor` の頼む側)
//!
//! 手元DB を書く計算は [`super::hand`]・[`super::backup`]・[`super::entry::factor`] が持つ。ここは、いつ・どの順に・何を覚えておくか

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{json, Value as J};

use super::conf::{Conf, BACKUP_FILE};
use super::entry::factor;
use super::front::held;
use super::hand::{self, iso};
use super::lots::day_of;
use super::masters::Masters;
use super::progress::Jobs;
use super::running::Running;
use super::shared_reports::table_name;
use super::store::{columns, shift_text, tuple, why, Done, Key, PageKey, Store};
use super::summary::from_chrono;
use super::{backup, close, daily, work};
use crate::access_bridge::{self, cscript, NotRun};
use crate::connection::{connect_readonly, file_state};
use crate::line_names::DEFINITIONS;
use crate::log;
use crate::pynum::round;
use crate::pyos;
use crate::pyjson;
use crate::source_db::Copier;

const BACKUP: &str = "nippou.services.local_backup";
const CSV: &str = "nippou.services.day_csv";
const SUMMARY: &str = "nippou.services.summary";
const FLASH: &str = "nippou.services.flash_report";
const OTHER: &str = "nippou.services.other_terminal";
/// 置き場所に届かなかったら、次に試すまで
const RETRY_AFTER: f64 = 60.0;
/// この秒のあいだ、打っているページとみなす
const EDITING_HOLD: f64 = 600.0;
const PULL_EVERY: f64 = 300.0;
const BUSY: &str = "ほかで写しています";
const KEEP_ASIDE: usize = 512;
const KEEP_SHIFTS: usize = 64;
const WHERE_FILE: &str = "集計CSVの出力先.json";

/// いまの時刻。`mono` は動き始めてからの秒、`awake` は PC が眠っていた分を除いた秒
#[derive(Clone, Copy, Default)]
pub struct Now {
    pub at: NaiveDateTime,
    pub mono: f64,
    pub awake: f64,
}

pub type Execute = Box<dyn Fn(&Path, Duration) -> Result<access_bridge::Done, NotRun> + Send + Sync>;

/// 外から聞くこと
pub struct Hooks {
    pub now: Box<dyn Fn() -> Now + Send + Sync>,
    /// いまテストモードか
    pub testing: Box<dyn Fn() -> bool + Send + Sync>,
}

/// 控えとそろえた結果
#[derive(Default)]
pub struct Moved {
    pub written: i64,
    pub removed: i64,
    pub pulled: i64,
    pub adopted: i64,
    pub pending: i64,
    pub error: String,
    pub shifts: Vec<Key>,
}

impl Moved {
    fn failed(error: String, pending: i64) -> Self {
        Self { error, pending, ..Self::default() }
    }
    pub fn message(&self) -> String {
        if !self.error.is_empty() {
            return format!("控え(LocalBackup): {}", self.error);
        }
        let parts: Vec<String> = [
            (self.written, format!("{}ページを写しました", self.written)),
            (self.removed, format!("{}ページを消しました", self.removed)),
            (self.pulled, format!("{}ページを手元へ戻しました", self.pulled)),
            (self.adopted, format!("ほかのPCが共有へ送っていた{}ページを送り済みにしました", self.adopted)),
        ].into_iter().filter(|(n, _)| *n > 0).map(|(_, t)| t).collect();
        format!("控え(LocalBackup): {}", if parts.is_empty() { "変わりありません".into() } else { parts.join("・") })
    }
    pub fn json(&self) -> J {
        json!({"written": self.written, "removed": self.removed, "pulled": self.pulled, "pending": self.pending, "error": self.error, "message": self.message()})
    }
}

/// 2つ目の出力先へ書いた結果
#[derive(Clone, Default)]
pub struct Copies {
    /// (出力先, 書いた所, わけ)
    pub copies: Vec<(PathBuf, String, String)>,
    pub held: Vec<String>,
    pub others: Vec<String>,
}

impl Copies {
    pub fn ok(&self) -> bool {
        self.held.is_empty() && self.copies.iter().all(|c| c.2.is_empty())
    }
    /// 答え(`{copies: [{dir, where, error}], held}`)から
    pub fn read(given: &J) -> Self {
        let t = |v: &J, n: &str| super::text(v, n).to_string();
        let copies = given["copies"].as_array().into_iter().flatten().map(|c| (t(c, "dir").into(), t(c, "where"), t(c, "error"))).collect();
        Self { copies, held: given["held"].as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect(), others: vec![] }
    }
    pub fn merge(mut self, other: Self) -> Self {
        self.copies.extend(other.copies);
        self.held.extend(other.held);
        self.others.extend(other.others);
        self
    }
    pub fn json(&self) -> J {
        let copies: Vec<J> = self.copies.iter().map(|(base, at, error)| json!({"dir": base.display().to_string(), "where": at, "ok": error.is_empty(), "error": error})).collect();
        json!({"copies": copies, "held": self.held, "others": self.others})
    }
    pub fn text(&self, what: &str) -> String {
        let mut parts = Vec::new();
        let ok: Vec<String> = self.copies.iter().filter(|c| c.2.is_empty()).map(|c| c.0.display().to_string()).collect();
        if !ok.is_empty() {
            let places: BTreeSet<&String> = ok.iter().collect();
            parts.push(format!("2つ目の出力先にも{what}を出しました({}件): {}", ok.len(), places.into_iter().cloned().collect::<Vec<_>>().join("・")));
        }
        parts.extend(self.copies.iter().filter(|c| !c.2.is_empty()).map(|(base, _, e)| format!("2つ目の出力先({})に{what}を出せませんでした: {e}", base.display())));
        if !self.others.is_empty() {
            parts.push(format!("2つ目の出力先の{what}({})は、そのラインのPCが直しを受け取ったときに書き直します", self.others.join("・")));
        }
        if !self.held.is_empty() {
            parts.push(format!("2つ目の出力先へは、まだ送れていない直がある{what}を出していません({})── 次に共有へ保存で送れたときに出します", self.held.join("・")));
        }
        parts.join("\n")
    }
}

/// ほかの端末が保存したページ
#[derive(Clone)]
struct Theirs {
    page: i64,
    pc: String,
    saved_at: String,
}

struct Seen {
    at: f64,
    unknown: Vec<Theirs>,
    latest: Option<Theirs>,
}

struct Replaced {
    at: f64,
    pc: String,
    saved_at: String,
}

/// 動いているあいだだけ覚えておくこと。並びは古い順
#[derive(Default)]
struct Memo {
    /// 画面の外から書いたページ → そのときの `awake`
    aside: Vec<(PageKey, f64)>,
    seen: Vec<(Key, Seen)>,
    replaced: Vec<(Key, Replaced)>,
    retry_at: f64,
    pulled_at: Option<f64>,
    editing: Option<(PageKey, f64)>,
}

/// いちばん後ろに置き直し、多すぎたら古いものから忘れる
fn remember<K: PartialEq, V>(all: &mut Vec<(K, V)>, key: K, value: V, keep: usize) {
    all.retain(|(k, _)| *k != key);
    all.push((key, value));
    let over = all.len().saturating_sub(keep);
    all.drain(..over);
}

pub struct Desk {
    pub conf: Arc<Conf>,
    pub copier: Arc<Copier>,
    pub masters: Masters,
    pub pc: String,
    /// いま動いている、止めたくない仕事
    pub running: Running,
    /// 長い仕事の進み具合
    pub jobs: Jobs,
    /// Access へ書く台本を動かす(試験では作り物に替える)
    pub execute: Execute,
    /// 控えへ写すページがある(答えを返したあとで写す)
    pub queued: AtomicBool,
    hooks: Hooks,
    memo: Mutex<Memo>,
    /// 控えへ写すのは、1つずつ
    flushing: Mutex<()>,
    /// 集計CSV を書くのは、1つずつ
    csv: Mutex<()>,
    pub(super) seen: Mutex<close::Seen>,
}

/// 控え・速報の、ラインの名前
pub(super) fn safe_line(line: &str) -> String {
    table_name("{line}", line)
}

/// 書いてから名前を替える(途中で切れても、前の中身が残る)
pub(super) fn put_text(path: &Path, text: &str) -> Result<(), String> {
    let mut tmp = path.to_path_buf().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    if let Some(folder) = path.parent() {
        pyos::make_dirs(folder)?;
    }
    std::fs::write(&tmp, pyos::os_text(text)).map_err(|e| pyos::open_text(&e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| pyos::error_text(&e, path))
}

fn sorted(keys: impl IntoIterator<Item = Key>) -> Vec<Key> {
    keys.into_iter().collect::<BTreeSet<_>>().into_iter().collect()
}

impl Desk {
    pub fn new(conf: Arc<Conf>, copier: Arc<Copier>, pc: &str, hooks: Hooks) -> Self {
        Self { conf, copier, masters: Masters::default(), pc: pc.into(), running: Running::default(), jobs: Jobs::default(), execute: Box::new(cscript), queued: AtomicBool::new(false), hooks, memo: Mutex::default(), flushing: Mutex::new(()), csv: Mutex::new(()), seen: Mutex::default() }
    }
    pub fn now(&self) -> Now {
        (self.hooks.now)()
    }
    pub fn testing(&self) -> bool {
        (self.hooks.testing)()
    }
    pub fn store(&self) -> Done<Store> {
        Store::open(&self.conf.sqlite_path())
    }
    pub(super) fn places(&self) -> J {
        json!([self.conf.sqlite_path().display().to_string()])
    }
    /// 手元DB への頼みごと
    pub fn hand(&self, act: &str, mut given: J) -> Done<J> {
        (given["act"], given["places"]) = (json!(act), self.places());
        hand::answer(&given, self.now().at)
    }

    // ---------------------------------------------------------------- ページを書く(page_writer)
    /// `given` は `{head, rows, test}`。`by_screen` は、いま開いている画面から(その画面には知らせない)
    pub fn save_page(&self, given: &J, by_screen: bool) -> Done<J> {
        let head = &given["head"];
        let got = self.hand("save", json!({"head": head, "rows": given["rows"], "test": given["test"], "mode": self.testing(), "pc": self.pc}))?;
        self.queued.store(true, Ordering::SeqCst);
        if !by_screen {
            let t = |n: &str| super::text(head, n).to_string();
            self.note_aside((t("report_date"), t("line"), t("shift"), head["page"].as_i64().unwrap_or(1)));
        }
        Ok(got)
    }
    pub fn delete_page(&self, key: &PageKey) -> Done<bool> {
        let gone = self.hand("delete_page", json!({"keys": [key]}))?;
        self.queued.fetch_or(gone == true, Ordering::SeqCst);
        self.note_aside(key.clone());
        Ok(gone == true)
    }
    fn note_aside(&self, key: PageKey) {
        let at = self.now().awake;
        remember(&mut held(&self.memo).aside, key, at, KEEP_ASIDE);
    }
    pub fn written_aside(&self) -> Vec<(PageKey, f64)> {
        held(&self.memo).aside.clone()
    }
    /// 共有へ送れた印
    pub fn mark_synced(&self, keys: &[PageKey]) -> Done<()> {
        self.queued.fetch_or(!keys.is_empty(), Ordering::SeqCst);
        keys.iter().try_for_each(|k| self.hand("synced", json!({"keys": [k]})).map(|_| ()))
    }

    // ---------------------------------------------------------------- 集計(summary)
    /// 集計の決まり(停止の名前・除く人)
    pub fn fill_rules(&self) -> J {
        let (labels, problem) = self.masters.stops(&self.conf, &self.copier, false).labels();
        let rules = self.masters.exclude(&self.conf, &self.copier, self.now().mono, false);
        json!({"stops": labels, "problem": problem, "workers": rules.workers, "teams": rules.teams, "roster": rules.roster})
    }
    fn refresh_with(&self, key: &Key, fill: &J) -> Done<bool> {
        let made = self.make_report(key, fill)?;
        if let Err(e) = self.flash(key) {
            log::error(FLASH, &format!("ライン速報で予期しないエラー {}/{}/{}\n{e}", key.0, key.1, key.2));
        }
        Ok(made)
    }
    fn make_report(&self, key: &Key, fill: &J) -> Done<bool> {
        Ok(self.hand("refresh", json!({"keys": [key], "fill": fill}))?[0] == true)
    }
    /// 1直の集計を作り直して、ライン速報も書く
    pub fn refresh_shift(&self, key: &Key) -> Done<bool> {
        self.refresh_with(key, &self.fill_rules())
    }
    /// 日報のある直を、日付 → 直 の順に
    pub(super) fn shifts_between(&self, store: &Store, start: NaiveDate, end: NaiveDate, line: Option<&str>) -> Done<Vec<Key>> {
        let mut found = match line {
            Some(line) => store.saved_shifts(from_chrono(start), from_chrono(end), line)?,
            None => store.all_saved_shifts(from_chrono(start), from_chrono(end))?,
        };
        found.sort_by(|a, b| (a.0, &a.1.2).cmp(&(b.0, &b.1.2)));
        Ok(found.into_iter().map(|(_, k)| k).collect())
    }
    pub fn rebuild(&self, start: NaiveDate, end: NaiveDate, line: Option<&str>) -> Done<J> {
        let (fill, keys) = (self.fill_rules(), self.shifts_between(&self.store()?, start, end, line)?);
        keys.iter().try_for_each(|k| self.refresh_with(k, &fill).map(|_| ()))?;
        let message = if keys.is_empty() { "作り直す集計はありませんでした".into() } else {
            log::info(SUMMARY, &format!("集計を作り直しました {start}〜{end}: {}直", keys.len()));
            format!("{start} 〜 {end} の集計を {}直ぶん作り直しました", keys.len())
        };
        Ok(json!({"shifts": keys.len(), "start": start.to_string(), "end": end.to_string(), "message": message}))
    }
    /// 無い集計・前の版の分け方で作った集計だけを作る。作った数
    pub fn fill_missing(&self, start: NaiveDate, end: NaiveDate, line: Option<&str>) -> Done<usize> {
        self.fill_with(start, end, line, |k, fill| self.refresh_with(k, fill))
    }
    fn fill_with(&self, start: NaiveDate, end: NaiveDate, line: Option<&str>, make: impl Fn(&Key, &J) -> Done<bool>) -> Done<usize> {
        let store = self.store()?;
        let lacking = store.lacking_shifts(self.shifts_between(&store, start, end, line)?)?;
        if lacking.is_empty() {
            return Ok(0);
        }
        let fill = self.fill_rules();
        lacking.iter().try_for_each(|k| make(k, &fill).map(|_| ()))?;
        Ok(lacking.len())
    }

    // ---------------------------------------------------------------- ライン速報(flash_report)
    fn flash(&self, (date, line, shift): &Key) -> Done<()> {
        let Some(folder) = self.conf.flash_dir() else { return Ok(()) };
        if line.is_empty() || *line != self.own_line() {
            return Ok(());
        }
        let Some(day) = day_of(date) else { return Ok(()) };
        let path = folder.join(format!("{}.json", safe_line(line)));
        let old = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<J>(&t).ok()).and_then(|v| v["date"].as_str().and_then(crate::pytime::iso_date));
        if old.is_some_and(|old| day < old) {
            return Ok(());
        }
        // 全部のページを集計から除いた直は、作っても集計が残らない。速報も書くと、いつまでも終わらない
        self.fill_with(day, day, Some(line), |k, fill| self.make_report(k, fill))?;
        let mut shifts = serde_json::Map::new();
        for (_, one) in self.store()?.reports_between(from_chrono(day), from_chrono(day), line)? {
            let was = shifts.get(&one.shift).and_then(J::as_f64).unwrap_or(0.0);
            shifts.insert(one.shift.clone(), json!(round(was + one.quantity, 1)));
        }
        let shifts_empty = shifts.is_empty();
        let total = round(shifts.values().filter_map(J::as_f64).sum::<f64>() + 0.0, 1);
        let goal = self.masters.targets(&self.conf, &self.copier).of(line);
        let body = json!({"line": line, "date": day.to_string(), "date_label": date, "shift": shift, "shift_count": shifts.get(shift).cloned().unwrap_or(json!(0.0)), "shifts": shifts, "day_total": if shifts_empty { json!(0) } else { json!(total) },
            "target": goal, "diff": goal.map(|g| round(total - g, 1)), "updated_at": iso(self.now().at)});
        if let Err(e) = put_text(&path, &pyjson::dumps_indent(&body, 1)) {
            log::warn(FLASH, &format!("ライン速報を書けませんでした(保存は済んでいます) {}: {e}", path.display()));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- 負荷係数(load_factor)
    fn factor(&self, act: &str, key: &Key) -> Done<J> {
        if !factor::applies(&key.1) {
            return Ok(if act == "following" { json!([]) } else { json!({"applied": false, "written": 0}) });
        }
        let (table, problem) = self.masters.factors(&self.conf, &self.copier);
        let backup = if self.refusal(&key.1).is_empty() { json!([]) } else { json!([self.backup_path(&key.1).display().to_string()]) };
        factor::answer(&self.store()?, key, &json!({"act": act, "table": table, "problem": problem, "pc": self.pc, "mode": self.testing(), "backup": backup}), self.now().at)
    }
    /// あとの直の係数を数え直す。変わった直
    pub fn recalculate_following(&self, key: &Key) -> Done<Vec<Key>> {
        Ok(super::push::shift_keys(&self.factor("following", key)?))
    }
    /// その直の係数とロット数を数え直す
    pub fn recalculate(&self, key: &Key) -> Done<J> {
        self.factor("recalculate", key)
    }

    // ---------------------------------------------------------------- 日ごとの集計CSV(day_csv)
    /// この端末が受け持つライン。決めていなければ空
    pub fn own_line(&self) -> String {
        if work::decided(&self.conf) { work::stored_line(&self.conf) } else { String::new() }
    }
    /// この端末が集計CSV を書かないわけ。書くなら空
    pub fn refusal(&self, line: &str) -> String {
        if !line.is_empty() && line == self.own_line() {
            return String::new();
        }
        format!("{line} の集計CSVは、{line} のPCが直しを受け取ったときに書き直します({line} のPCが動いていれば5分以内・止まっていれば次に起動したとき)。入ったかは「記録を見る」の「集計CSV」の欄で見られます")
    }
    /// 直した直のあと: 係数 → 集計 → 集計CSV。知らせの文を返す
    pub fn settle(&self, shifts: &[Key], factors: bool) -> Done<Vec<String>> {
        let (mut keys, mut notes) = (sorted(shifts.iter().cloned()), Vec::new());
        let told = |notes: &mut Vec<String>, (d, l, s): &Key, what: &str, e: String| {
            log::error(CSV, &format!("{what}ませんでした {d}/{l}/{s}\n{e}"));
            notes.push(format!("{d} {l} {s} の{what}ませんでした: {e}"));
        };
        if factors {
            let mut all: BTreeSet<Key> = keys.iter().cloned().collect();
            for key in keys.iter().filter(|k| self.refusal(&k.1).is_empty()) {
                let work = || -> Done<Vec<Key>> {
                    if !self.store()?.page_numbers(key)?.is_empty() {
                        self.recalculate(key)?;
                    }
                    self.recalculate_following(key)
                };
                match work() {
                    Ok(next) => all.extend(next),
                    Err(e) => told(&mut notes, key, "負荷係数を数え直せ", e),
                }
            }
            keys = all.into_iter().collect();
        }
        for key in &keys {
            if factors && self.refusal(&key.1).is_empty() && !self.store()?.page_numbers(key)?.is_empty() {
                if let Err(e) = self.recalculate(key) {
                    told(&mut notes, key, "負荷係数を数え直せ", e);
                }
            }
            if let Err(e) = self.refresh_shift(key) {
                told(&mut notes, key, "集計を作り直せ", e);
            }
        }
        let days: BTreeSet<(&String, &String)> = keys.iter().map(|k| (&k.0, &k.1)).collect();
        for (date, line) in days {
            let store = self.store()?;
            let tests: Vec<Key> = store.test_shifts()?;
            if keys.iter().filter(|k| k.0 == *date && k.1 == *line).all(|k| tests.contains(k)) || !self.worth_writing(&store, date, line)? {
                continue;
            }
            drop(store);
            let refused = self.refusal(line);
            if !refused.is_empty() {
                log::info(CSV, &format!("集計CSVを書きませんでした(ほかのライン) {date}/{line}"));
                notes.push(refused);
                continue;
            }
            match self.write_day(date, line) {
                Ok(got) => {
                    let folder = super::text(&got, "folder");
                    log::info(CSV, &format!("集計CSVを書き直しました {date}/{line} → {folder}"));
                    notes.push(format!("{date} {line} の集計CSVを {folder} に書き直しました"));
                }
                Err(e) => {
                    log::error(CSV, &format!("集計CSVを書き直せませんでした {date}/{line}\n{e}"));
                    notes.push(format!("{date} {line} の集計CSVを書き直せませんでした(1分ごとに書き直します): {e}"));
                }
            }
        }
        Ok(notes)
    }
    /// 本番の日報があるか、前に書いた集計CSV があるか
    fn worth_writing(&self, store: &Store, date: &str, line: &str) -> Done<bool> {
        let tests = store.test_shifts()?;
        let real = store.page_keys(line)?.iter().any(|k| k.0 == date && !tests.iter().any(|t| (&t.0, &t.1, &t.2) == (&k.0, &k.1, &k.2)));
        let p = daily::spots(&self.conf.report_dir(), date, line);
        Ok(real || [p.aggregate, p.detail, p.stops].iter().any(|p| p.exists()))
    }
    /// 1日ぶんの集計CSV を、渡された所へ。置いたフォルダを返す
    pub fn put_day(&self, date: &str, line: &str, base: &Path) -> Done<J> {
        if let Some(day) = day_of(date) {
            self.fill_missing(day, day, Some(line))?;
        }
        let got = daily::answer(&json!({"line": line, "places": self.places(), "copied": false, "date": date, "base": base.display().to_string()}))?;
        match got["failed"].as_str() {
            Some(e) => Err(e.into()),
            None => Ok(got),
        }
    }
    /// 正式な出力先へ、1日ぶん。書けなければ覚えておく(1分ごとに書き直す)
    pub fn write_day(&self, date: &str, line: &str) -> Done<J> {
        let base = self.conf.report_dir();
        {
            let _one = held(&self.csv);
            match self.put_day(date, line, &base) {
                Ok(got) => {
                    self.paid(date, line);
                    self.note_output_dir(line, &base);
                    Ok(got)
                }
                Err(e) => {
                    self.owe(date, line, &e);
                    Err(e)
                }
            }
        }
    }
    /// 集計CSV を書く番を取る
    pub fn csv_turn<T>(&self, work: impl FnOnce() -> T) -> T {
        let _one = held(&self.csv);
        work()
    }
    pub fn owe(&self, date: &str, line: &str, error: &str) {
        let short: String = error.chars().take(500).collect();
        if let Err(e) = self.hand("owe", json!({"date": date, "line": line, "error": short})) {
            log::error(CSV, &format!("書けなかった日を覚えられませんでした {date}/{line}\n{e}"));
        }
    }
    fn paid(&self, date: &str, line: &str) {
        let _ = self.hand("paid", json!({"date": date, "line": line}));
    }
    /// 書けていない日(作業日・ライン・いつ・わけ)
    pub fn owed(&self) -> Done<Vec<[String; 4]>> {
        self.store()?.owed()
    }
    /// 書けていなかった集計CSV を書き直す
    pub fn retry_owed(&self) -> Done<Vec<String>> {
        let mut notes = Vec::new();
        for [date, line, ..] in self.owed()? {
            let own = self.own_line();
            if own.is_empty() {
                continue;
            }
            if own != line || !self.worth_writing(&self.store()?, &date, &line)? {
                self.paid(&date, &line);
                continue;
            }
            match self.write_day(&date, &line) {
                Ok(got) => {
                    let folder = super::text(&got, "folder");
                    log::info(CSV, &format!("書けていなかった集計CSVを書き直しました {date}/{line} → {folder}"));
                    notes.push(format!("{date} {line} の集計CSVを {folder} に書き直しました"));
                }
                Err(e) => {
                    log::warn(CSV, &format!("集計CSVをまだ書けません {date}/{line}: {e}"));
                    notes.push(format!("{date} {line} の集計CSVをまだ書けません: {e}"));
                }
            }
        }
        Ok(notes)
    }
    fn where_file(&self, line: &str) -> PathBuf {
        self.backup_path(line).with_file_name(WHERE_FILE)
    }
    /// この端末の出力先を、控えの隣に残す(管理者の画面が読む)
    fn note_output_dir(&self, line: &str, base: &Path) {
        let path = self.where_file(line);
        if !self.reachable() || !path.parent().is_some_and(Path::is_dir) {
            return;
        }
        let shown = base.display().to_string();
        let known = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<J>(&t).ok());
        if known.is_some_and(|k| k["dir"] == shown) {
            return;
        }
        let body = json!({"dir": shown, "real": real_path(base), "pc": self.pc, "at": iso(self.now().at)});
        if let Err(e) = std::fs::write(&path, pyos::os_text(&pyjson::dumps(&body))) {
            log::error(CSV, &format!("集計CSVの出力先を控えに残せませんでした {line}\n{}", pyos::open_text(&e, &path)));
        }
    }
    /// そのラインのPC の出力先と、その PC
    pub fn output_dir_of(&self, line: &str) -> Option<(String, String)> {
        let got: J = serde_json::from_str(&std::fs::read_to_string(self.where_file(line)).ok()?).ok()?;
        let at = ["real", "dir"].iter().map(|n| &got[*n]).find(|v| pyjson::truthy(v))?;
        Some((pyjson::py_str(at), got.get("pc").map_or_else(String::new, pyjson::py_str)))
    }

    // ---------------------------------------------------------------- 2つ目の出力先(second_output)
    pub fn extra_dirs(&self) -> Vec<PathBuf> {
        self.conf.summary_dirs().split_off(1)
    }
    fn copy_days(&self, ready: &[&(String, String)], out: &mut Copies) {
        for base in self.extra_dirs() {
            for (date, line) in ready {
                out.copies.push(match self.put_day(date, line, &base) {
                    Ok(got) => (base.clone(), super::text(&got, "folder").into(), String::new()),
                    Err(e) => {
                        log::error("nippou.reporting.csv_export", &format!("集計CSVを2つ目の出力先へ書けませんでした: {}\n{e}", base.display()));
                        (base.clone(), String::new(), e)
                    }
                });
            }
        }
    }
    fn unsent_days(&self) -> Done<BTreeSet<(String, String)>> {
        Ok(self.store()?.unsent_shifts()?.into_iter().map(|k| (k.0, k.1)).collect())
    }
    /// 共有へ送ったあと
    pub fn second_after_push(&self, keys: &[PageKey]) -> Done<Copies> {
        let tests = self.store()?.test_shifts()?;
        let days: BTreeSet<(String, String)> = keys.iter().filter(|k| !tests.iter().any(|t| (&t.0, &t.1, &t.2) == (&k.0, &k.1, &k.2))).map(|k| (k.0.clone(), k.1.clone())).collect();
        let mut out = Copies::default();
        if self.extra_dirs().is_empty() || days.is_empty() {
            return Ok(out);
        }
        let unsent = self.unsent_days()?;
        let (own, others): (Vec<_>, Vec<_>) = days.iter().partition(|d| self.refusal(&d.1).is_empty());
        let (held, ready): (Vec<_>, Vec<_>) = own.into_iter().partition(|d| unsent.contains(*d));
        let shown = |all: &[&(String, String)]| all.iter().map(|(d, l)| format!("{d} {l}")).collect::<Vec<_>>();
        (out.held, out.others) = (shown(&held), shown(&others));
        self.copy_days(&ready, &mut out);
        if !out.held.is_empty() {
            log::info("nippou.services.second_output", &format!("2つ目の出力先へは待ちます(未送信の直がある日): {}", out.held.join(", ")));
        }
        Ok(out)
    }
    /// 控えから取り込んだあと
    fn second_after_pull(&self, days: &BTreeSet<(String, String)>) -> Done<Copies> {
        let mut out = Copies::default();
        if self.extra_dirs().is_empty() || days.is_empty() {
            return Ok(out);
        }
        let unsent = self.unsent_days()?;
        let (held, ready): (Vec<_>, Vec<_>) = days.iter().partition(|d| unsent.contains(*d));
        let ready: Vec<_> = ready.into_iter().filter(|d| self.refusal(&d.1).is_empty()).collect();
        out.held = held.iter().map(|(d, l)| format!("{d} {l}")).collect();
        self.copy_days(&ready, &mut out);
        Ok(out)
    }

    // ---------------------------------------------------------------- 控え(local_backup)
    pub fn note_editing(&self, key: &PageKey) {
        let at = self.now().mono;
        held(&self.memo).editing = Some((key.clone(), at));
    }
    fn editing(&self) -> Option<PageKey> {
        let now = self.now().mono;
        held(&self.memo).editing.as_ref().filter(|(_, at)| now - at < EDITING_HOLD).map(|(k, _)| k.clone())
    }
    /// 控えを作ってよい場所(`LocalBackup` の上)
    fn backup_base(&self) -> PathBuf {
        let root = self.conf.backup_root();
        root.parent().map_or_else(|| root.clone(), Path::to_path_buf)
    }
    pub fn backup_path(&self, line: &str) -> PathBuf {
        self.conf.backup_root().join(safe_line(line)).join(BACKUP_FILE)
    }
    pub fn reachable(&self) -> bool {
        self.backup_base().is_dir()
    }
    fn backing_off(&self) -> bool {
        self.now().mono < held(&self.memo).retry_at
    }
    fn base_missing(&self) -> String {
        format!("控えの置き場所 {} に届きません(届くようになったら写します)", self.backup_base().display())
    }
    fn backup_given(&self, lines: &BTreeSet<&String>) -> J {
        let base = self.backup_base();
        let files: serde_json::Map<String, J> = lines.iter().map(|l| (l.to_string(), json!(self.backup_path(l).strip_prefix(&base).map(|p| p.display().to_string()).unwrap_or_default()))).collect();
        json!({"places": self.places(), "base": [base.display().to_string()], "files": files, "editing": self.editing(), "pc": self.pc})
    }
    fn take(&self, got: &J) -> Moved {
        let n = |name: &str| got[name].as_i64().unwrap_or(0);
        for one in got["replaced"].as_array().into_iter().flatten() {
            if let Some(key) = super::push::page_keys(&json!([one[0]])).pop() {
                self.note_replaced(&key, one[1].as_str().unwrap_or(""), one[2].as_str().unwrap_or(""));
            }
        }
        Moved { written: n("written"), removed: n("removed"), pulled: n("pulled"), adopted: n("adopted"), pending: n("pending"), error: super::text(got, "error").into(), shifts: super::push::shift_keys(&got["shifts"]) }
    }
    /// 控えへ写すのを待っているページの数
    fn waiting(&self) -> Done<i64> {
        Ok(self.store()?.backup_waiting()?.len() as i64)
    }
    /// 手元の直しを控えへ写す。`wait` は、ほかが写し終わるのを待つ長さ
    pub fn flush(&self, force: bool, wait: Option<Duration>) -> Done<Moved> {
        let until = Instant::now() + wait.unwrap_or_default();
        let _one = loop {
            match self.flushing.try_lock() {
                Ok(one) => break one,
                Err(TryLockError::Poisoned(one)) => break one.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                Err(TryLockError::WouldBlock) => return Ok(Moved::failed(BUSY.into(), self.waiting()?)),
            }
        };
        let waiting = self.store()?.backup_waiting()?;
        let pending = waiting.len() as i64;
        if pending == 0 {
            return Ok(Moved::default());
        }
        if !force && self.backing_off() {
            return Ok(Moved::failed(self.base_missing(), pending));
        }
        if !self.reachable() {
            let now = self.now().mono;
            held(&self.memo).retry_at = now + RETRY_AFTER;
            return Ok(Moved::failed(self.base_missing(), pending));
        }
        let got = match backup::flush(&self.backup_given(&waiting.iter().map(|k| &k.1).collect()), self.now().at) {
            Ok(got) => got,
            Err(e) => {
                log::warn(BACKUP, &format!("控えへ写せませんでした: {e}"));
                return Ok(Moved::failed(format!("控えへ写せませんでした: {e}"), pending));
            }
        };
        let mut moved = self.take(&got);
        self.settle_pulled(&moved.shifts, &moved.shifts.iter().cloned().collect())?;
        moved.pending = self.waiting()?;
        if moved.error.is_empty() {
            held(&self.memo).retry_at = 0.0;
        }
        Ok(moved)
    }
    /// 裏で写す(保存の返事のあと)
    pub fn flush_soon(&self) {
        match self.flush(false, Some(Duration::from_secs(30))) {
            Ok(m) if m.written + m.pulled + m.removed > 0 => log::info(BACKUP, &m.message()),
            Ok(_) => {}
            Err(e) => log::error(BACKUP, &format!("控えへ写す途中で予期しないエラー\n{e}")),
        }
    }
    /// 控えの新しいページを手元へ
    pub fn pull(&self, line: &str) -> Done<Moved> {
        if !self.reachable() {
            return Ok(Moved::failed(self.base_missing(), 0));
        }
        let (name, path) = (line.to_string(), self.backup_path(line));
        let mut given = self.backup_given(&BTreeSet::from([&name]));
        given["line"] = json!(line);
        let got = match backup::pull(&given, self.now().at) {
            Ok(got) => got,
            Err(e) => {
                log::warn(BACKUP, &format!("控えを読めませんでした(手元はそのまま。次の回にやり直します) {}: {e}", path.display()));
                return Ok(Moved::failed(format!("{} を読めませんでした: {e}", path.display()), self.waiting()?));
            }
        };
        let mut moved = self.take(&got);
        let lost = super::push::shift_keys(&got["lost"]);
        let mut csv: BTreeSet<Key> = lost.iter().cloned().collect();
        if got["first"] != true {
            csv.extend(moved.shifts.iter().cloned());
        }
        self.settle_pulled(&sorted(moved.shifts.iter().cloned().chain(lost)), &csv)?;
        moved.pending = self.waiting()?;
        Ok(moved)
    }
    /// 動いているあいだは、5分ごとに
    pub fn pull_if_due(&self, line: &str) -> Done<Option<Moved>> {
        let now = self.now().mono;
        {
            let mut memo = held(&self.memo);
            if memo.pulled_at.is_some_and(|at| now - at < PULL_EVERY) {
                return Ok(None);
            }
            memo.pulled_at = Some(now);
        }
        let moved = self.pull(line)?;
        if moved.pulled + moved.removed > 0 {
            log::info(BACKUP, &format!("控えから取り込みました(動いているあいだ): {}", moved.message()));
        }
        Ok(Some(moved))
    }
    /// 控えの1直を呼び出す
    pub fn import_shift(&self, key: &Key) -> Done<Moved> {
        let mut given = self.backup_given(&BTreeSet::from([&key.1]));
        (given["line"], given["date"], given["shift"]) = (json!(key.1), json!(key.0), json!(key.2));
        let mut moved = self.take(&backup::import(&given, self.now().at)?);
        moved.pending = 0;
        self.refresh_all(&moved.shifts);
        Ok(moved)
    }
    fn refresh_all(&self, shifts: &[Key]) {
        for key in shifts {
            if let Err(e) = self.refresh_shift(key) {
                log::error(BACKUP, &format!("戻した直の集計を作り直せませんでした {}/{}/{}\n{e}", key.0, key.1, key.2));
            }
        }
    }
    /// 控えから戻した直: 集計を作り直し、`csv` の直は集計CSV も書き直す
    fn settle_pulled(&self, shifts: &[Key], csv: &BTreeSet<Key>) -> Done<()> {
        let (csv, rest): (Vec<Key>, Vec<Key>) = shifts.iter().cloned().partition(|k| csv.contains(k));
        self.refresh_all(&rest);
        if csv.is_empty() {
            return Ok(());
        }
        let days: BTreeSet<(String, String)> = csv.iter().map(|k| (k.0.clone(), k.1.clone())).collect();
        for (date, line) in days.iter().filter(|d| self.refusal(&d.1).is_empty()) {
            self.owe(date, line, "控えから取り込んだ直しを、まだ書いていません");
        }
        for note in self.settle(&csv, true)? {
            log::info(BACKUP, &format!("控えから戻した直: {note}"));
        }
        match self.csv_turn(|| self.second_after_pull(&days)) {
            Ok(out) if !(out.copies.is_empty() && out.held.is_empty()) => log::info(BACKUP, &format!("控えから戻した直(2つ目): {}", out.text("集計CSV"))),
            Ok(_) => {}
            Err(e) => log::error(BACKUP, &format!("控えから戻した直の2つ目の出力先へ書けませんでした\n{e}")),
        }
        Ok(())
    }
    /// 控えのあるライン。知っているラインが先
    pub fn backup_lines(&self) -> Vec<String> {
        let found: BTreeSet<String> = std::fs::read_dir(self.conf.backup_root()).into_iter().flatten().flatten()
            .filter(|e| e.path().join(BACKUP_FILE).exists()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        let known: Vec<String> = DEFINITIONS.iter().map(|d| d.official).filter(|l| found.contains(&safe_line(l))).map(str::to_string).collect();
        let more = found.into_iter().filter(|f| !known.iter().any(|k| safe_line(k) == *f));
        known.iter().cloned().chain(more).collect()
    }
    /// 控えにある直の一覧。新しい順
    pub fn backup_shifts(&self, line: &str, limit: usize) -> Done<Vec<J>> {
        let path = self.backup_path(line);
        if !file_state(&path).map_err(|e| e.to_string())? {
            return Ok(vec![]);
        }
        struct One { key: Key, pages: Vec<i64>, raw: String, synced: bool, workers: Vec<String>, test: bool }
        let conn = connect_readonly(&path, Duration::from_secs(10)).map_err(|e| e.to_string())?;
        let test = if columns(&conn, "daily_header").map_err(why)?.iter().any(|c| c == "test_mark") { "test_mark" } else { "0" };
        let mut found: Vec<One> = Vec::new();
        let mut st = conn.prepare(&format!("SELECT report_date, line, shift, page, COALESCE(saved_at, ''), COALESCE(dirty, 0), COALESCE(worker, ''), COALESCE({test}, 0) FROM daily_header WHERE line=?")).map_err(why)?;
        let rows = st.query_map([line], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?, r.get::<_, String>(6)?, r.get::<_, i64>(7)?))).map_err(why)?;
        for row in rows {
            let (key, page, saved_at, dirty, worker, test): (Key, _, _, _, _, _) = row.map_err(why)?;
            let at = found.iter().position(|o| o.key == key).unwrap_or_else(|| {
                found.push(One { key, pages: vec![], raw: String::new(), synced: true, workers: vec![], test: false });
                found.len() - 1
            });
            let one = &mut found[at];
            one.test |= test != 0;
            one.pages.push(page);
            one.raw = one.raw.clone().max(saved_at);
            one.synced &= dirty == 0;
            for name in worker.split_whitespace().map(str::to_string) {
                if !one.workers.contains(&name) {
                    one.workers.push(name);
                }
            }
        }
        let mut out: Vec<(String, String, J)> = found.into_iter().map(|mut o| {
            o.pages.sort();
            let chars: Vec<char> = o.raw.chars().collect();
            let part = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
            let shown = if chars.len() >= 16 { format!("{} {}", part(5, 10), part(11, 16)) } else { o.raw.clone() };
            let day = day_of(&o.key.0).map_or_else(String::new, |d| d.to_string());
            let one = json!({"report_date": o.key.0, "line": o.key.1, "shift": o.key.2, "pages": o.pages, "saved_at_raw": o.raw, "synced": o.synced, "workers": o.workers, "test": o.test, "saved_at": shown, "day": day});
            (day, o.raw, one)
        }).collect();
        out.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
        out.truncate(limit);
        Ok(out.into_iter().map(|o| o.2).collect())
    }
    pub fn backup_status(&self) -> J {
        let pending = self.store().and_then(|s| s.backup_waiting()).map_or(0, |w| w.len());
        json!({"base": self.backup_base().display().to_string(), "root": self.conf.backup_root().display().to_string(), "reachable": self.reachable(), "pending": pending})
    }

    // ---------------------------------------------------------------- ほかの端末(other_terminal)
    fn note_replaced(&self, key: &PageKey, pc: &str, saved_at: &str) {
        let (at, shift) = (self.now().mono, (key.0.clone(), key.1.clone(), key.2.clone()));
        let mut memo = held(&self.memo);
        let before = memo.replaced.iter().find(|(k, r)| *k == shift && r.pc == pc).map_or("", |(_, r)| r.saved_at.as_str());
        let saved_at = before.max(saved_at).to_string();
        remember(&mut memo.replaced, shift, Replaced { at, pc: pc.into(), saved_at }, KEEP_SHIFTS);
    }
    /// 控えに、この端末の知らないページが無いか見る
    pub fn look_around(&self, key: &Key) {
        if self.backing_off() || !self.reachable() {
            return;
        }
        match self.scan(key) {
            Ok(seen) => {
                if !seen.unknown.is_empty() {
                    let pages: Vec<String> = seen.unknown.iter().map(|p| tuple(&[json!(p.page), json!(p.pc), json!(p.saved_at)])).collect();
                    log::info(OTHER, &format!("ほかの端末が保存した、この端末の知らないページがあります {} [{}]", shift_text(key), pages.join(", ")));
                }
                remember(&mut held(&self.memo).seen, key.clone(), seen, KEEP_SHIFTS);
            }
            Err(e) => log::error(OTHER, &format!("控えでほかの端末のページを確かめられませんでした {}\n{e}", shift_text(key))),
        }
    }
    fn scan(&self, key: &Key) -> Done<Seen> {
        let mut seen = Seen { at: self.now().mono, unknown: vec![], latest: None };
        let mine = self.store()?.page_prints(key)?;
        let path = self.backup_path(&key.1);
        if !file_state(&path).map_err(|e| e.to_string())? {
            return Ok(seen);
        }
        let conn = connect_readonly(&path, Duration::from_secs(10)).map_err(|e| e.to_string())?;
        if !columns(&conn, "daily_header").map_err(why)?.iter().any(|c| c == "saved_pc") {
            return Ok(seen);
        }
        let mut st = conn.prepare("SELECT page, COALESCE(saved_pc, ''), COALESCE(saved_at, ''), COALESCE(content_hash, '') FROM daily_header WHERE report_date=? AND line=? AND shift=? ORDER BY page").map_err(why)?;
        let rows = st.query_map([&key.0, &key.1, &key.2], |r| Ok((Theirs { page: r.get(0)?, pc: r.get(1)?, saved_at: r.get(2)? }, r.get::<_, String>(3)?))).map_err(why)?;
        for row in rows {
            let (one, print) = row.map_err(why)?;
            if one.pc.is_empty() || one.pc == self.pc {
                continue;
            }
            if seen.latest.as_ref().is_none_or(|l| one.saved_at > l.saved_at) {
                seen.latest = Some(one.clone());
            }
            let known = mine.iter().any(|(page, now, base)| *page == one.page && (print == *now || print == *base));
            if !print.is_empty() && !known {
                seen.unknown.push(one);
            }
        }
        Ok(seen)
    }
    /// 覚えていること(画面の知らせを作る所へ渡す)
    pub fn others_told(&self) -> J {
        let page = |p: &Theirs| json!({"pc": p.pc, "saved_at": p.saved_at});
        let memo = held(&self.memo);
        let more = memo.replaced.iter().map(|(k, _)| k).filter(|k| !memo.seen.iter().any(|(s, _)| s == *k));
        memo.seen.iter().map(|(k, _)| k).chain(more).map(|key| {
            let seen = memo.seen.iter().find(|(k, _)| k == key).map(|(_, s)| json!({"at": s.at, "unknown": s.unknown.iter().map(page).collect::<Vec<_>>(), "latest_other": s.latest.as_ref().map(page)}));
            let replaced = memo.replaced.iter().find(|(k, _)| k == key).map(|(_, r)| json!({"at": r.at, "pc": r.pc, "saved_at": r.saved_at}));
            json!({"key": key, "seen": seen, "replaced": replaced})
        }).collect()
    }
}

/// 共有の道を、割り当てた文字(`Z:`)の無い形に
/// 共有のフォルダか(`\\サーバー\…`)
pub(super) fn is_shared(path: &str) -> bool {
    path.replace('/', r"\").starts_with(r"\\")
}
pub(super) fn real_path(path: &Path) -> String {
    let text = std::fs::canonicalize(path).unwrap_or_else(|_| pyos::abspath(path)).display().to_string();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).into(),
    }
}
