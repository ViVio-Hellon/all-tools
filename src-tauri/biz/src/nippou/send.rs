//! 共有へ保存する(元: `services/push_flow.py` `push_history.py` と、`pusher` `standard_time` `paper_files` `month_rollover` の頼む側)

use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, NaiveDateTime};
use nippou_core::csv::Month;
use serde_json::{json, Value as J};

use super::desk::{Copies, Desk};
use super::entry::{around, checks};
use super::hand::iso;
use super::lots::day_of;
use super::progress::Step;
use super::push::{answer_with, page_keys};
use super::shared_reports::{is_sqlite, table_name};
use super::store::{page_text, shift_key, Done, Kept, Key, PageKey, Store};
use super::summary::from_chrono;
use super::{month, paper, rest, text};
use crate::access_bridge::{check_concurrent_access, Runner};
use crate::log;
use crate::pynum::is_space;

const FLOW: &str = "nippou.services.push_flow";
const PUSHER: &str = "nippou.access_bridge.pusher";
const STANDARD: &str = "nippou.services.standard_time";
pub const PUSH_ACTION: &str = "共有への保存";
pub const ROLLOVER_ACTION: &str = "月替わりの書き出し";
pub const AUTO_PRESSED_BY: &str = "(自動確定)";
pub const VIA_AUTO_CLOSE: &str = "残り5分の自動確定";
pub const VIA_SWEEP: &str = "次の直の画面が拾って送った";
/// 1回に送るページと直
const BATCH_PAGES: usize = 25;
const BATCH_SHIFTS: usize = 10;
const MAX_MONTHS: usize = 12;
/// 表の名前
pub const TABLES: [(&str, &str); 5] = [
    ("header", "T_日報ヘッダー_{line}"), ("detail", "T_日報明細_{line}"), ("summary", "T_日報集計_{line}"), ("lots", "T_日報集計明細_{line}"), ("stops", "T_日報停止明細_{line}"),
];

/// 「共有へ保存」を押したこと
#[derive(Clone)]
pub struct Pressed {
    pub at: String,
    pub key_text: String,
    pub by: String,
    pub via: String,
}

/// 送れなかったページ
pub struct Failed {
    pub key: PageKey,
    /// 種類と番号の付いた文
    pub error: String,
    pub message: String,
}

/// 送った結果
#[derive(Default)]
pub struct Sent {
    pub succeeded: Vec<PageKey>,
    pub failed: Vec<Failed>,
    pub warning: String,
    pub summaries: usize,
    /// 中止して、送らなかったページの数
    pub stopped: usize,
    pub notices: Vec<String>,
    no_stops45: Vec<PageKey>,
}

/// 書き出した月の結果と、2つ目の出力先の結果
pub type Roll = (J, Option<Copies>);

/// 送ったあとにしたこと
#[derive(Default)]
pub struct After {
    pub second: Copies,
    /// 標準作業時間の知らせ
    pub standard: String,
    pub paper: String,
    pub rolls: Vec<Roll>,
}

impl After {
    pub fn lines(&self) -> Vec<String> {
        [self.second.text("送った日の集計CSV"), self.standard.clone(), self.paper.clone()].into_iter().filter(|t| !t.is_empty()).collect()
    }
    pub fn roll_lines(&self) -> (Vec<String>, Copies) {
        roll_lines(&self.rolls)
    }
}

pub fn roll_lines(rolls: &[Roll]) -> (Vec<String>, Copies) {
    let (mut lines, mut all) = (Vec::new(), Copies::default());
    for (result, extra) in rolls {
        lines.push(text(result, "message").to_string());
        if let Some(extra) = extra {
            lines.extend(Some(extra.text("月別の書き出し")).filter(|t| !t.is_empty()));
            all = all.merge(extra.clone());
        }
    }
    (lines, all)
}

/// 32けたの番号
pub fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write(crate::pyos::unique().as_bytes());
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

fn words(text: &str) -> String {
    text.split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

fn shift_of(k: &PageKey) -> Key {
    (k.0.clone(), k.1.clone(), k.2.clone())
}

/// 古い直から
pub fn oldest_first(keys: impl IntoIterator<Item = Key>) -> Vec<Key> {
    let mut all: Vec<Key> = keys.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
    all.sort_by(|a, b| (day_of(&a.0), shift_key(&a.2), &a.1).cmp(&(day_of(&b.0), shift_key(&b.2), &b.1)));
    all
}

impl Desk {
    fn dest(&self, act: &str, mut given: J) -> J {
        let path = self.conf.access_db().display().to_string();
        let tables: J = TABLES.iter().map(|(k, t)| (k.to_string(), json!(t))).collect::<serde_json::Map<_, _>>().into();
        (given["act"], given["places"], given["dest"], given["tables"]) = (json!(act), self.places(), json!({"places": [path], "shown": path}), tables);
        given
    }
    /// 共有の DB への頼みごと
    pub fn share(&self, act: &str, given: J) -> Done<J> {
        answer_with(&self.dest(act, given), self.now().at, &Runner { execute: &self.execute, ..Runner::default() })
    }

    // ---------------------------------------------------------------- 送る(pusher)
    fn log_sync(&self, kind: &str, line: &str, status: &str, detail: &str) -> Done<()> {
        let table = TABLES.iter().find(|t| t.0 == kind).map_or("", |t| t.1);
        self.hand("log", json!({"direction": "push", "table": table_name(table, line), "status": status, "detail": detail})).map(|_| ())
    }
    /// 送っていないページと直の集計を送る。`only` は、その直だけ
    pub fn send(&self, only: Option<&[Key]>) -> Done<Sent> {
        let _busy = self.running.begin(PUSH_ACTION);
        let (path, mut out) = (self.conf.access_db(), Sent::default());
        let lite = is_sqlite(&path);
        if !lite {
            let others = check_concurrent_access(&path);
            if others.others_may_be_editing() {
                out.warning = others.message().into();
                log::warn(PUSHER, &format!("concurrent access detected before push: {}", out.warning));
            }
        }
        let pending = self.store()?.unsent_pages()?;
        let pages: Vec<PageKey> = pending.iter().filter(|k| only.is_none_or(|all| all.contains(&shift_of(k)))).cloned().collect();
        let sending: BTreeSet<Key> = pages.iter().map(shift_of).collect();
        let held: BTreeSet<Key> = pending.iter().map(shift_of).filter(|k| !sending.contains(k)).collect();
        self.jobs.step(Step { phase: "send", total: Some(pages.len()), done: Some(0), ..Step::default() });
        let (turn, mut done) = (new_id(), 0);
        for chunk in pages.chunks(if lite { BATCH_PAGES } else { 1 }) {
            if self.jobs.stop_requested() {
                out.stopped = pages.len() - done;
                break;
            }
            let (first, last) = (&chunk[0], &chunk[chunk.len() - 1]);
            let head = format!("{} {} {} {}ページ", first.0, first.1, first.2, first.3);
            let label = if chunk.len() == 1 { head } else { format!("{head} 〜 {} {} {}ページ", last.0, last.2, last.3) };
            self.jobs.step(Step { label: Some(&label), ..Step::default() });
            self.send_pages(chunk, lite, &turn, &mut out)?;
            done += chunk.len();
            self.jobs.step(Step { done: Some(done), ..Step::default() });
        }
        if out.stopped == 0 && lite {
            out.summaries = self.send_summaries(&held)?;
        }
        if let [first, more @ ..] = &out.no_stops45[..] {
            let more = if more.is_empty() { String::new() } else { format!(" ほか{}ページ", more.len()) };
            out.notices.push(format!("Access の表に作業停止④⑤の列が無いので、④⑤は共有へ出ていません(手元には残っています。{} {} {} {}ページ{more})", first.0, first.1, first.2, first.3));
        }
        Ok(out)
    }
    fn send_pages(&self, chunk: &[PageKey], lite: bool, turn: &str, out: &mut Sent) -> Done<()> {
        let got = self.share("pages", json!({"keys": chunk, "turn": turn}))?;
        let sent = page_keys(&got["sent"]);
        if got["ok"] == true {
            self.mark_synced(&sent)?;
            out.succeeded.extend(sent.iter().cloned());
            if got["dropped"] == true {
                out.no_stops45.extend(sent.iter().cloned());
            }
            let mut lines: BTreeMap<&str, usize> = BTreeMap::new();
            sent.iter().for_each(|k| *lines.entry(&k.1).or_default() += 1);
            return lines.into_iter().try_for_each(|(line, n)| self.log_sync("header", line, "success", &if lite { format!("{n}ページ") } else { String::new() }));
        }
        // 束で送れなければ、1枚ずつ
        if lite && chunk.len() > 1 {
            return sent.iter().try_for_each(|k| self.send_pages(std::slice::from_ref(k), lite, turn, out));
        }
        let (error, message) = refused(&got);
        for key in sent {
            if let Some(held) = got["held"].as_str() {
                log::warn(PUSHER, &format!("送りませんでした key={}: {held}", page_text(&key)));
            }
            self.log_sync("header", &key.1, "error", got["held"].as_str().unwrap_or(&error))?;
            out.failed.push(Failed { key, error: error.clone(), message: message.clone() });
        }
        Ok(())
    }
    /// 直の集計を送る。送った直の数
    fn send_summaries(&self, held: &BTreeSet<Key>) -> Done<usize> {
        let keys: Vec<Key> = self.store()?.unsent_reports()?.into_iter().filter(|k| !held.contains(k)).collect();
        self.jobs.step(Step { phase: "send_summary", total: Some(keys.len()), done: Some(0), ..Step::default() });
        let (mut sent, mut done) = (0, 0);
        for chunk in keys.chunks(BATCH_SHIFTS) {
            if self.jobs.stop_requested() {
                break;
            }
            let more = if chunk.len() > 1 { format!(" ほか{}直", chunk.len() - 1) } else { String::new() };
            self.jobs.step(Step { label: Some(&format!("{} {} {}{more}", chunk[0].0, chunk[0].1, chunk[0].2)), ..Step::default() });
            sent += self.send_reports(chunk)?;
            done += chunk.len();
            self.jobs.step(Step { done: Some(done), ..Step::default() });
        }
        Ok(sent)
    }
    fn send_reports(&self, keys: &[Key]) -> Done<usize> {
        let got = self.share("summaries", json!({"keys": keys}))?;
        if got["ok"] == true {
            keys.iter().try_for_each(|k| self.hand("report_synced", json!({"date": k.0, "line": k.1, "shift": k.2})).map(|_| ()))?;
            return Ok(keys.len());
        }
        if keys.len() > 1 {
            return keys.iter().map(|k| self.send_reports(std::slice::from_ref(k))).sum();
        }
        self.log_sync("summary", &keys[0].1, "error", "集計の反映に失敗しました")?;
        Ok(0)
    }

    // ---------------------------------------------------------------- 押した記録(push_history)
    pub fn pressed_now(&self, (date, line, shift): &Key, via: &str, by: &str) -> Done<Pressed> {
        let mut by: String = words(by).chars().take(40).collect();
        if by.is_empty() && !date.is_empty() {
            by = self.store()?.shift_workers(&(date.clone(), line.clone(), shift.clone()))?.join("・");
        }
        Ok(Pressed { at: iso(self.now().at), key_text: format!("{date} {shift}").trim().into(), by, via: via.into() })
    }
    pub fn pressed_auto(&self, (date, _, shift): &Key, via: &str) -> Pressed {
        Pressed { at: iso(self.now().at), key_text: format!("{date} {shift}").trim().into(), by: AUTO_PRESSED_BY.into(), via: via.into() }
    }
    /// 押した記録の1行
    pub fn history_row(&self, store: &Store, pressed: &Pressed, key: &Key, pages: usize, (result, failed, detail): (&str, usize, &str)) -> Done<J> {
        Ok(json!({"id": new_id(), "pressed_at": pressed.at, "report_date": key.0, "line": key.1, "shift": key.2, "pages": pages, "worker": store.shift_workers(key)?.join("・"), "result": result,
            "failed_pages": failed, "detail": detail, "pressed_key": pressed.key_text, "pressed_by": pressed.by, "via": pressed.via, "terminal": self.pc}))
    }
    pub fn add_history(&self, rows: Vec<J>) -> Done<Vec<J>> {
        self.hand("history", json!({"rows": rows}))?;
        Ok(rows)
    }
    pub fn record_push(&self, pressed: &Pressed, sent: &Sent, current: &Key) -> Done<Vec<J>> {
        let mut shifts: BTreeMap<Key, (usize, usize, Vec<&str>)> = BTreeMap::new();
        for key in &sent.succeeded {
            shifts.entry(shift_of(key)).or_default().0 += 1;
        }
        for one in &sent.failed {
            let slot = shifts.entry(shift_of(&one.key)).or_default();
            slot.1 += 1;
            let why = crate::pynum::strip(if one.message.is_empty() { &one.error } else { &one.message });
            if !why.is_empty() && !slot.2.contains(&why) {
                slot.2.push(why);
            }
        }
        let (store, mut rows) = (self.store()?, Vec::new());
        for (key, (ok, ng, why)) in shifts {
            let result = if ng == 0 { "送れた" } else if ok == 0 { "送れなかった" } else { "一部送れなかった" };
            let later = backfill_note(&store, &key)?;
            let detail: Vec<&str> = later.iter().map(String::as_str).chain(why).collect();
            rows.push(self.history_row(&store, pressed, &key, ok + ng, (result, ng, &detail.join(" / ")))?);
        }
        if rows.is_empty() {
            rows.push(self.history_row(&store, pressed, current, 0, ("送るもの無し", 0, ""))?);
        }
        drop(store);
        self.add_history(rows)
    }
    /// 直すところがあって送らなかった
    pub fn record_blocked(&self, pressed: &Pressed, reports: &[checks::Report]) -> Done<Vec<J>> {
        let (store, mut rows) = (self.store()?, Vec::new());
        for r in reports {
            let [first, more @ ..] = &r.findings[..] else { continue };
            let more = if more.is_empty() { String::new() } else { format!("(ほか{}件)", more.len()) };
            rows.push(self.history_row(&store, pressed, &r.key, r.pages, ("関門で止めた", 0, &format!("{}{more}", first.message)))?);
        }
        drop(store);
        self.add_history(rows)
    }
    /// 記録を残して、共有へも写す。うまくいかなくても、送ったことは変わらない
    pub fn keep_history(&self, record: &dyn Fn() -> Done<()>) {
        if let Err(e) = record() {
            return log::error(FLOW, &format!("共有保存の履歴を残せませんでした\n{e}"));
        }
        if let Err(e) = self.share_history() {
            log::error(FLOW, &format!("共有保存の履歴を共有へ写せませんでした\n{e}"));
        }
    }
    fn share_history(&self) -> Done<()> {
        if !is_sqlite(&self.conf.access_db()) || self.store()?.unshared_history()?.is_empty() {
            return Ok(());
        }
        let ids = self.share("history", json!({}))?["shared"].clone();
        self.hand("history_shared", json!({"ids": ids})).map(|_| ())
    }
    /// その直を共有へ保存したかの印
    pub fn push_mark(&self, key: &Key) -> Done<J> {
        let store = self.store()?;
        let unsent = store.unsent_shifts()?.iter().filter(|k| *k == key).count();
        Ok(around::push_mark(store.page_numbers(key)?.len(), unsent, &store.pressed(key)?, self.now().at))
    }

    // ---------------------------------------------------------------- 送ったあと(push_flow)
    pub fn after_push(&self, sent: &Sent, history: Option<&dyn Fn() -> Done<()>>) -> After {
        let mut done = After::default();
        let at = |n: usize, label: &str| self.jobs.step(Step { done: Some(n), label: Some(label), ..Step::default() });
        self.jobs.step(Step { phase: "after", total: Some(4), done: Some(0), label: Some("集計CSV(2つ目の出力先)"), ..Step::default() });
        done.second = guarded(self.csv_turn(|| self.second_after_push(&sent.succeeded)));
        let shifts: BTreeSet<Key> = sent.succeeded.iter().map(shift_of).collect();
        match self.settle(&shifts.iter().cloned().collect::<Vec<_>>(), false) {
            Ok(notes) => notes.iter().for_each(|n| log::info(FLOW, &format!("共有へ送ったあと: {n}"))),
            Err(e) => log::error(FLOW, &format!("送った日の集計CSV(1つ目)を書き直せませんでした\n{e}")),
        }
        at(1, "共有保存の履歴");
        if let Some(record) = history {
            self.keep_history(record);
        }
        at(2, "標準作業時間");
        done.standard = self.standard_after_push(shifts.iter().cloned().collect()).unwrap_or_else(|e| {
            log::error(FLOW, &format!("標準作業時間へ写せませんでした\n{e}"));
            Flushed { error: e, ..Flushed::default() }.message()
        });
        at(3, "印刷用HTML");
        done.paper = self.paper_after_push(sent);
        self.jobs.step(Step { done: Some(4), ..Step::default() });
        self.jobs.step(Step { phase: "month", ..Step::default() });
        if sent.failed.is_empty() {
            done.rolls = self.catch_up_months(true);
        }
        done
    }

    // ---------------------------------------------------------------- 標準作業時間(standard_time)
    fn standard_after_push(&self, keys: Vec<Key>) -> Done<String> {
        self.hand("time_queue", json!({"keys": keys}))?;
        Ok(self.standard_flush()?.message())
    }
    /// 期間の直の集計を、共有の標準作業時間へ写す
    pub fn standard_backfill(&self, start: NaiveDate, end: NaiveDate, line: &str) -> Done<J> {
        let keys: Vec<Key> = self.store()?.kept_between(from_chrono(start), from_chrono(end), line)?.iter().map(Kept::key).collect();
        self.hand("time_queue", json!({"keys": keys}))?;
        let got = self.standard_flush()?;
        Ok(json!({"shifts": got.shifts, "rows": got.rows, "standards": got.standards, "pending": got.pending, "error": got.error, "path": self.conf.standard_db().display().to_string(), "message": got.message()}))
    }
    /// 共有から消した直を、標準作業時間からも外す。できなくても、次の共有へ保存で外れる
    pub fn standard_gone(&self, keys: &[Key]) {
        if keys.is_empty() {
            return;
        }
        if let Err(e) = self.hand("time_queue", json!({"keys": keys})).and_then(|_| self.standard_flush()) {
            log::error("nippou.services.shift_removal", &format!("標準作業時間から外せませんでした(次の共有へ保存で外れます)\n{e}"));
        }
    }
    /// 待っている直を、共有の標準作業時間へ写す
    fn standard_flush(&self) -> Done<Flushed> {
        let store = self.store()?;
        let waiting = store.time_waiting()?;
        if waiting.is_empty() {
            return Ok(Flushed::default());
        }
        let (members, problem) = self.masters.staff(&self.conf, &self.copier);
        if !problem.is_empty() {
            log::warn(STANDARD, &format!("標準作業時間: 班員名簿を読めませんでした(共有にある班は上書きしません): {problem}"));
        }
        let roster: serde_json::Map<String, J> = members.into_iter().filter(|m| !m.team.is_empty()).map(|m| (m.name, json!(m.team))).collect();
        let rows = store.shift_rows()?;
        let windows: Vec<Option<(i64, i64)>> = waiting.iter().map(|key| {
            let rules = checks::rules(&rows, &checks::Ask { key: key.clone(), codes: BTreeSet::new(), admin: false, skip: false, screen: None }, false);
            rest::shift_window(&rules.start, &rules.latest_end())
        }).collect();
        drop(store);
        let got = self.share("standard", json!({"standard": [self.conf.standard_db().display().to_string()], "keys": waiting, "roster": roster, "roster_unread": !problem.is_empty(), "windows": windows, "terminal": self.pc}))?;
        if !text(&got, "error").is_empty() {
            return Ok(Flushed { pending: waiting.len(), error: text(&got, "error").into(), ..Flushed::default() });
        }
        self.hand("time_unqueue", json!({"keys": waiting}))?;
        let lines: Vec<&str> = got["lines"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
        Ok(Flushed { shifts: waiting.len(), rows: got["rows"].as_i64().unwrap_or(0), standards: got["standards"].as_i64().unwrap_or(0), lines: lines.join("・"), problem, ..Flushed::default() })
    }

    // ---------------------------------------------------------------- 印刷用HTML(paper_files)
    /// 紙に載せるページごとの印(後日作成・自動・テスト)
    pub fn paper_stamps(&self, key: &Key) -> Done<(J, bool)> {
        let (store, mut stamps) = (self.store()?, BTreeMap::<i64, String>::new());
        let (pages, test) = (store.entry_pages(key)?, store.test_marks(key)?.contains(&true));
        let rules = self.masters.exclude(&self.conf, &self.copier, self.now().mono, false);
        for page in &pages {
            let mut marks = Vec::new();
            if test {
                marks.push("テストデータ(テストモードで作った直。集計には入りません)".to_string());
            }
            if rules.hits(page.head.first().map_or("", String::as_str)) {
                marks.push("自動".into());
            }
            if let Some([opened, terminal, note]) = store.backfill_of(&(key.0.clone(), key.1.clone(), key.2.clone(), page.page))? {
                marks.push(around::backfill_text(&opened, &terminal, &note));
            }
            if !marks.is_empty() {
                stamps.insert(page.page, marks.join(" / "));
            }
        }
        Ok((stamps.into_iter().map(|(n, t)| (n.to_string(), json!(t))).collect::<serde_json::Map<_, _>>().into(), test))
    }
    /// 紙への頼みごと
    pub fn paper(&self, act: &str, key: &Key, mut given: J) -> Done<J> {
        // 残す紙が無い直(ページが無い・テスト)では、集計も作らない
        let marks = self.store()?.test_marks(key)?;
        let needed = act != "keep" || !marks.is_empty() && !marks.contains(&true);
        if let Some(day) = day_of(&key.0).filter(|_| needed) {
            self.fill_missing(day, day, Some(&key.1))?;
        }
        let (stamps, test) = self.paper_stamps(key)?;
        for (name, v) in [("act", json!(act)), ("places", self.places()), ("copied", json!(false)), ("report_date", json!(key.0)), ("line", json!(key.1)), ("shift", json!(key.2)), ("stamps", stamps), ("test", json!(test)), ("at", json!(self.now().at.format("%Y-%m-%d %H:%M:%S").to_string()))] {
            given[name] = v;
        }
        Ok(paper::answer(&given)?["view"].clone())
    }
    /// 直の紙を、出力先へ残す。`{files, errors, dir, skipped?}`
    pub fn keep_paper(&self, key: &Key) -> J {
        self.paper("keep", key, json!({"save": self.conf.report_dir().display().to_string()})).unwrap_or_else(|e| {
            log::error("nippou.services.paper_files", &format!("印刷用HTMLを残せませんでした {}/{}/{}\n{e}", key.0, key.1, key.2));
            json!({"files": [], "errors": [e], "dir": ""})
        })
    }
    fn paper_after_push(&self, sent: &Sent) -> String {
        let failed: BTreeSet<Key> = sent.failed.iter().map(|f| shift_of(&f.key)).collect();
        let (mut files, mut errors, mut folders) = (0, Vec::new(), Vec::<String>::new());
        for key in oldest_first(sent.succeeded.iter().map(shift_of)).iter().filter(|k| !failed.contains(k)) {
            let got = self.keep_paper(key);
            files += got["files"].as_array().map_or(0, Vec::len);
            errors.extend(got["errors"].as_array().into_iter().flatten().filter_map(J::as_str).map(|e| format!("{} {} {e}", key.0, key.2)));
            let dir = text(&got, "dir");
            if !dir.is_empty() && !folders.iter().any(|f| f == dir) {
                folders.push(dir.into());
            }
        }
        if files == 0 {
            return errors.first().map_or_else(String::new, |e| format!("印刷用HTMLを出力先へ残せませんでした: {e}"));
        }
        let more = if errors.is_empty() { String::new() } else { format!("。残せなかったページ: {}", errors.join("・")) };
        format!("印刷用HTML: {files}ページを残しました({}){more}", folders.join("、"))
    }

    // ---------------------------------------------------------------- 月替わり(month_rollover)
    fn month_given(&self) -> J {
        json!({"places": self.places(), "own": self.own_line(), "shared": self.conf.access_db().display().to_string(), "placed": self.conf.access_placed(), "table": TABLES[0].1})
    }
    /// 1か月ぶん。(結果, 2つ目の出力先の結果, 済んだと覚えたか)
    fn roll(&self, more: J) -> Done<(J, Option<Copies>, bool)> {
        let (mut given, now) = (self.month_given(), self.now().at);
        for (name, v) in more.as_object().into_iter().flatten() {
            given[name] = v.clone();
        }
        let ready = month::plan(&given, now)?;
        let (year, month) = (ready["decision"]["year"].as_i64().unwrap_or(0) as i32, ready["decision"]["month"].as_u64().unwrap_or(0) as u32);
        // 見送る月は、集計も作らない
        if ready["decision"]["due"] == true && !(given["hold"] == true && self.store()?.month_has_pending(Month { year: year as u32, month })?) {
            let day = |plus: u32| {
                chrono::NaiveDate::from_ymd_opt(year + (month + plus > 12) as i32, (month + plus - 1) % 12 + 1, 1)
            };
            if let (Some(start), Some(next)) = (day(0), day(1)) {
                for line in ready["lines"].as_array().into_iter().flatten().filter_map(J::as_str) {
                    self.fill_missing(start, next.pred_opt().unwrap_or(next), Some(line))?;
                }
            }
        }
        let extras: Vec<String> = self.extra_dirs().iter().map(|p| p.display().to_string()).collect();
        (given["base"], given["extras"]) = (json!(self.conf.monthly_dir().display().to_string()), json!(extras));
        let got = self.csv_turn(|| month::run_for(&given, now))?;
        if let Some(e) = got["failed"].as_str() {
            return Err(e.into());
        }
        let second = got["second"].is_object().then(|| Copies::read(&got["second"]));
        Ok((got["result"].clone(), second, got["settled"] == true))
    }
    /// 書き出していない月を、古い月から。`hold`: 送っていない直がある月は見送る
    pub fn catch_up_months(&self, hold: bool) -> Vec<Roll> {
        let mut done = Vec::new();
        let mut work = |now: NaiveDateTime| -> Done<()> {
            if month::check_for(&self.month_given(), now)?["due"] != true {
                return Ok(());
            }
            let _busy = self.running.begin(ROLLOVER_ACTION);
            for _ in 0..MAX_MONTHS {
                let (result, extra, settled) = self.roll(json!({"hold": hold}))?;
                if result["decision"]["due"] != true {
                    break;
                }
                done.push((result, extra));
                if !settled {
                    break;
                }
            }
            Ok(())
        };
        if let Err(e) = work(self.now().at) {
            log::error(FLOW, &format!("月替わりの後始末に失敗しました\n{e}"));
            return Vec::new();
        }
        done
    }
    /// 月を指定して書き出す
    pub fn redo_month(&self, month: [i64; 2]) -> Done<(J, Copies)> {
        self.roll(json!({"month": month})).map(|(result, extra, _)| (result, extra.unwrap_or_default()))
    }
}

fn guarded(done: Done<Copies>) -> Copies {
    done.unwrap_or_else(|e| {
        log::error(FLOW, &format!("集計CSVの2つ目の出力先へ出せませんでした\n{e}"));
        Copies::default()
    })
}

/// 標準作業時間へ写した結果
#[derive(Default)]
struct Flushed {
    shifts: usize,
    rows: i64,
    standards: i64,
    pending: usize,
    error: String,
    lines: String,
    /// 班員名簿を読めなかったわけ
    problem: String,
}

impl Flushed {
    fn message(&self) -> String {
        let Self { shifts, rows, standards, pending, error, lines, problem } = self;
        if !error.is_empty() {
            return format!("標準作業時間に写せませんでした({error})── 直{pending}つぶんは次の「共有へ保存」で写します");
        }
        if *shifts == 0 {
            return String::new();
        }
        let told = format!("標準作業時間: 直{shifts}つぶん({rows}行)を蓄積し、{lines} の標準 {standards}件を出し直しました");
        if problem.is_empty() { told } else { format!("{told}(班員名簿を読めなかったので、班は共有にあった班のまま・無い直は「不明」で入れました。名簿が読めるようになったら「標準作業時間に過去ぶんを入れる」で付け直せます: {problem})") }
    }
}

/// 断りの文(種類と番号の付いたもの, わけだけ)
pub fn refused(got: &J) -> (String, String) {
    let message = got["held"].as_str().unwrap_or_else(|| text(got, "message")).to_string();
    let kind = got["kind"].as_str().unwrap_or(if got["locked"] == true { "LOCK_CONFLICT" } else { "UNKNOWN" });
    let number = got["number"].as_i64().map_or_else(|| "None".into(), |n| n.to_string());
    (format!("[{kind}] {number}: {message}"), message)
}

/// 後から作ったページの知らせ
fn backfill_note(store: &Store, key: &Key) -> Done<Option<String>> {
    let (mut pages, mut first) = (Vec::new(), None);
    for page in store.page_numbers(key)? {
        if let Some([opened, terminal, note]) = store.backfill_of(&(key.0.clone(), key.1.clone(), key.2.clone(), page))? {
            pages.push(page.to_string());
            first.get_or_insert_with(|| around::backfill_text(&opened, &terminal, &note));
        }
    }
    Ok(first.map(|t| format!("ページ{}は{t}", pages.join("・"))))
}
