//! 直の終わり(元: `services/shift_close.py` `handover.py` `rebuild_all.py` `app/auto_time.py` と、`close_shift` の道)

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{json, Value as J};

use super::desk::{put_text, safe_line, Desk};
use super::entry::around::{self, Gate};
use super::entry::checks::{self, Ask, Report};
use super::entry::clock::date_text;
use super::entry::grid::Grid;
use super::entry::screen::Screen;
use super::front::held;
use super::hand::HEAD;
use super::lots::day_of;
use super::progress::Step;
use super::rights::Rights;
use super::send::{oldest_first, VIA_AUTO_CLOSE, VIA_SWEEP};
use super::store::{shift_text, Done, Key, PageKey};
use super::work::{decided, Work};
use crate::log;
use crate::pyjson::{dumps_indent, py_repr};
use crate::pytime::iso_date;

const ROUTE: &str = "nippou.app.routes.entry";
const AUTO: &str = "nippou.app.auto_time";
const CLOSE: &str = "nippou.services.shift_close";
const HANDOVER: &str = "nippou.services.handover";
const REBUILD: &str = "nippou.services.rebuild_all";
/// 直の終わりの、この分より前から自動で確定する
const CLOSE_MINUTES: i64 = 5;
const OVERDUE_EVERY: f64 = 120.0;
const ASKED_EVERY: f64 = 300.0;
const REQUEST_FILE: &str = "集計の作り直し.json";
const DONE_FILE: &str = "集計の作り直し済み.json";

/// 動いているあいだだけ覚えておくこと
#[derive(Default)]
pub struct Seen {
    /// もう確定した直。同時に2つの画面から来ても、1度だけにする
    closed: BTreeSet<Key>,
    overdue_at: Option<f64>,
    asked_at: Option<f64>,
}

/// 確定の結果と、押した記録(名前・ライン・添え書き)
pub struct Closed {
    pub body: J,
    /// 控えへ写し残しがある。答えを返したあとで写す
    pub queued: bool,
}

/// 1直の結果
#[derive(Default)]
struct Outcome {
    ran: bool,
    reason: String,
    key: Key,
    minutes_left: i64,
    pages: usize,
    findings: Vec<String>,
    pushed: usize,
    push_note: String,
    unmarked: bool,
    after_note: String,
}

impl Outcome {
    fn message(&self) -> String {
        if !self.ran {
            return self.reason.clone();
        }
        let when = if self.minutes_left > 0 { format!("残り{}分で", self.minutes_left) } else { "終了時刻を過ぎたので".into() };
        let mut out = format!("{} の{when}、打ってあるぶんを確定しました({}ページ)", self.key.2, self.pages);
        if self.unmarked {
            out += "。ただし締めた印を残せませんでした(次にもう一度試します)";
        }
        if !self.findings.is_empty() {
            out += &format!("。直すところが{}件あります", self.findings.len());
        }
        if self.pushed > 0 {
            out += &format!("。共有へも送りました({}件)", self.pushed);
        }
        for note in [&self.push_note, &self.after_note].into_iter().filter(|n| !n.is_empty()) {
            out += &format!("。{note}");
        }
        out + "。紙が要るときは「印刷」から出してください"
    }
    fn json(&self) -> J {
        json!({"ran": self.ran, "reason": self.reason, "report_date": self.key.0, "line": self.key.1, "shift": self.key.2, "minutes_left": self.minutes_left, "pages": self.pages, "findings": self.findings,
            "pushed": self.pushed, "push_note": self.push_note, "after_note": self.after_note, "marked": !self.unmarked, "message": self.message()})
    }
    fn add_note(&mut self, note: &str) {
        if !self.push_note.is_empty() {
            self.push_note += "。";
        }
        self.push_note += note;
    }
}

fn logged<T>(name: &str, what: &str, done: Done<T>) -> Option<T> {
    done.inspect_err(|e| log::error(name, &format!("{what}\n{e}"))).ok()
}

/// `every` 秒たっていれば true。見た時刻を覚える
fn due(at: &mut Option<f64>, now: f64, every: f64) -> bool {
    if at.is_some_and(|was| now - was < every) {
        return false;
    }
    *at = Some(now);
    true
}

fn names(keys: &[Key]) -> String {
    keys.iter().map(|k| format!("{} {}", k.0, k.2)).collect::<Vec<_>>().join("、")
}

impl Desk {
    /// 画面が1分ごとに聞く。終わりの近い直・終わった直を確定して、共有へ送る
    pub fn close(&self, work: &Work, rights: &Rights, press: &dyn Fn(&str, &str, &str)) -> Done<Closed> {
        let (now, day) = (self.now(), work.day_shift());
        let (rows, mine) = (self.store()?.shift_rows()?, decided(&self.conf));
        let clock = work.clock(&rows);
        let queued = logged(ROUTE, "控えへの写し直しを頼めませんでした", self.store()?.backup_waiting()).is_some_and(|w| !w.is_empty());
        if !work.recall.active && mine {
            logged(ROUTE, "控えからの取り込み(動いているあいだ)で失敗しました", self.pull_if_due(&work.terminal_line));
            self.rebuild_if_asked(&work.terminal_line);
        }
        for note in logged(ROUTE, "書けなかった集計CSVの書き直しで失敗しました", self.retry_owed()).unwrap_or_default() {
            log::info(ROUTE, &format!("集計CSV: {note}"));
        }
        if due(&mut held(&self.seen).overdue_at, now.mono, OVERDUE_EVERY) && mine {
            let left = self.left_behind(&work.current_key(&rows, now.at), work.editor(rights));
            if let Some(left) = logged(ROUTE, "放置の直の書き直しで失敗しました", left) {
                around::write_overdue(&self.overdue_path(), &left, now.at.date());
            }
        }
        // いまの直は、終わりが近いときだけ
        let current = (date_text(clock.today(now.at, day)), work.line.clone(), clock.now(now.at, day));
        let left = clock.minutes_left(now.at, day);
        if !work.recall.active {
            if let Some(waiting) = logged(ROUTE, "時間の自動割り振りで失敗しました", self.store().and_then(|s| s.unsent_shifts())) {
                let all: BTreeSet<Key> = waiting.into_iter().filter(|k| k.1 == work.line && (left <= CLOSE_MINUTES || *k != current)).collect();
                for note in self.split_times(&all, work, rights) {
                    log::info(ROUTE, &format!("自動確定: {note}"));
                }
            }
        }
        let result = self.close_current(&current, left, work.recall.active)?;
        if result.ran {
            press("shift_close", &work.line, &format!("{}/{}/残り{}分", current.0, current.2, result.minutes_left));
        }
        let swept = if work.recall.active { Vec::new() } else { self.sweep(&current)? };
        let mut body = result.json();
        body["swept"] = swept.iter().map(Outcome::json).collect();
        if result.ran {
            body["sound_cue"] = json!("auto_closed");
        }
        if let Some(last) = swept.last() {
            press("shift_close_sweep", &work.line, &swept.iter().map(|r| format!("{}/{}", r.key.0, r.key.2)).collect::<Vec<_>>().join("、"));
            let mut note = format!("終わっていた {} を確定しました", names(&swept.iter().map(|r| r.key.clone()).collect::<Vec<_>>()));
            if last.pushed > 0 {
                note += &format!("。共有へも送りました({}件)", last.pushed);
            } else if !last.push_note.is_empty() {
                note += &format!("。{}", last.push_note);
            }
            if !last.after_note.is_empty() {
                note += &format!("。{}", last.after_note);
            }
            body["message"] = json!(if result.ran { format!("{}\n{note}", result.message()) } else { note });
        }
        Ok(Closed { body, queued })
    }

    // ---------------------------------------------------------------- 確定(shift_close)
    fn close_current(&self, key: &Key, left: i64, recall: bool) -> Done<Outcome> {
        let mut out = Outcome { key: key.clone(), minutes_left: left, ..Outcome::default() };
        let store = self.store()?;
        let day = day_of(&key.0).map_or_else(String::new, |d| d.to_string());
        out.reason = if recall {
            "過去データを開いているので見送ります".into()
        } else if store.closed(&day, &key.1, &key.2)? {
            format!("{} は確定済みです", key.2)
        } else if left > CLOSE_MINUTES {
            format!("{} の終了まで{left}分(まだ早い)", key.2)
        } else if store.page_numbers(key)?.is_empty() {
            format!("{} には打ってあるものがありません", key.2)
        } else if !held(&self.seen).closed.insert(key.clone()) {
            format!("{} は確定済みです", key.2)
        } else {
            drop(store);
            self.settle_shift(&mut out)?;
            self.push_if_clean(&mut out, VIA_AUTO_CLOSE, key, false);
            self.note_closed(&out);
            return Ok(out);
        };
        Ok(out)
    }

    /// 終わったのに確定していない直を、あとから確定する
    fn sweep(&self, current: &Key) -> Done<Vec<Outcome>> {
        let (store, mut keys) = (self.store()?, Vec::<Key>::new());
        for key in store.unsent_shifts()? {
            if key == *current || keys.contains(&key) || key.1 != current.1 {
                continue;
            }
            let Some(day) = day_of(&key.0) else { continue };
            if !store.closed(&day.to_string(), &key.1, &key.2)? {
                keys.push(key);
            }
        }
        drop(store);
        let mut done = Vec::new();
        for key in keys {
            if held(&self.seen).closed.insert(key.clone()) {
                let mut one = Outcome { key, ..Outcome::default() };
                self.settle_shift(&mut one)?;
                self.note_closed(&one);
                done.push(one);
            }
        }
        if let Some(last) = done.last_mut() {
            self.push_if_clean(last, VIA_SWEEP, current, true);
            log::info(CLOSE, &format!("終わった直を{}件あとから締めました: {}", done.len(), names(&done.iter().map(|r| r.key.clone()).collect::<Vec<_>>())));
        }
        Ok(done)
    }

    /// 確かめて、集計を作り直し、締めた印を残す
    fn settle_shift(&self, out: &mut Outcome) -> Done<()> {
        let (key, name) = (out.key.clone(), shift_text(&out.key));
        if let Some(report) = logged(CLOSE, &format!("自動確定のチェックでエラー key={name}"), self.check_shift(&key, false)) {
            out.findings = report.findings.into_iter().map(|f| f.message).collect();
        }
        logged(CLOSE, &format!("自動確定の集計でエラー key={name}"), self.refresh_shift(&key));
        out.pages = self.store()?.page_numbers(&key)?.len();
        match day_of(&key.0) {
            None => {
                out.unmarked = true;
                log::warn(CLOSE, &format!("報告日を読めないので締めた印を残せません key={name}"));
            }
            Some(day) => {
                let marked = self.hand("closed", json!({"date": day.to_string(), "line": key.1, "shift": key.2}));
                out.unmarked = logged(CLOSE, &format!("自動確定の印でエラー key={name}"), marked).is_none();
            }
        }
        if out.unmarked {
            held(&self.seen).closed.remove(&key);
        }
        out.ran = true;
        Ok(())
    }
    fn note_closed(&self, r: &Outcome) {
        log::info(CLOSE, &format!("自動確定しました key={} 残り{}分 ページ={} 指摘={} 送信={}", shift_text(&r.key), r.minutes_left, r.pages, r.findings.len(), r.pushed));
    }

    fn check_shift(&self, key: &Key, admin: bool) -> Done<Report> {
        checks::run(&self.store()?, &Ask { key: key.clone(), codes: self.stop_codes(), admin, skip: false, screen: None })
    }
    /// 送る前に、送る直を全部確かめる
    pub fn check_unsent(&self, keys: &[Key]) -> Done<Vec<Report>> {
        self.check_sending(keys, false, |_| false)
    }
    /// `skip`: その直の、途中までの保存を通すか
    pub fn check_sending(&self, keys: &[Key], admin: bool, skip: impl Fn(&Key) -> bool) -> Done<Vec<Report>> {
        let (codes, store) = (self.stop_codes(), self.store()?);
        self.jobs.step(Step { phase: "check", total: Some(keys.len()), done: Some(0), ..Step::default() });
        keys.iter().enumerate().map(|(i, key)| {
            self.jobs.step(Step { label: Some(&format!("{} {} {}", key.0, key.1, key.2)), ..Step::default() });
            let report = checks::run(&store, &Ask { key: key.clone(), codes: codes.clone(), admin, skip: skip(key), screen: None });
            self.jobs.step(Step { done: Some(i + 1), ..Step::default() });
            report
        }).collect()
    }

    /// 直すところが無ければ共有へ送る。`past` は、いまの直のほかを1直ずつ(直すところのある直だけ残す)
    fn push_if_clean(&self, out: &mut Outcome, via: &str, current: &Key, past: bool) {
        let ready = self.store().and_then(|s| s.unsent_shifts()).and_then(|all| {
            let keys: Vec<Key> = oldest_first(all).into_iter().filter(|k| (k == current) != past).collect();
            let reports = self.check_unsent(&keys)?;
            Ok((keys, reports))
        });
        let Some((mut keys, reports)) = logged(CLOSE, "自動送信の前のチェックでエラー", ready) else {
            out.push_note = "共有へは送っていません(確かめられませんでした)".into();
            return;
        };
        let pressed = self.pressed_auto(current, via);
        let blocked: Vec<Report> = reports.into_iter().filter(|r| !r.findings.is_empty()).collect();
        keys.retain(|k| !blocked.iter().any(|r| r.key == *k));
        if !blocked.is_empty() {
            let held = blocked.iter().map(Report::key_text).collect::<Vec<_>>().join("、");
            self.keep_history(&|| self.record_blocked(&pressed, &blocked).map(|_| ()));
            if !past || keys.is_empty() {
                out.push_note = format!("直すところがあるので共有へは送っていません({held})");
                return log::info(CLOSE, &format!("自動送信を見送りました: {held}"));
            }
            out.push_note = format!("直すところがある直は送っていません({held})");
            log::info(CLOSE, &format!("自動送信: {held} は止め、{}直を送ります", keys.len()));
        }
        if keys.is_empty() {
            out.push_note = "共有へ未送信のものはありません".into();
            return;
        }
        let sent = match self.send(Some(&keys)) {
            Ok(sent) => sent,
            Err(e) => {
                log::error(CLOSE, &format!("自動送信に失敗しました\n{e}"));
                out.push_note = format!("共有へ送れませんでした({e})");
                return;
            }
        };
        out.pushed = sent.succeeded.len();
        if !sent.failed.is_empty() {
            out.add_note(&format!("共有へ送れなかったものが{}件あります", sent.failed.len()));
        }
        sent.notices.iter().for_each(|n| out.add_note(n));
        if out.pushed > 0 || !sent.failed.is_empty() {
            let done = self.after_push(&sent, Some(&|| self.record_push(&pressed, &sent, current).map(|_| ())));
            let lines = std::iter::once(done.paper.clone()).chain(done.roll_lines().0);
            out.after_note = lines.filter(|t| !t.is_empty()).collect::<Vec<_>>().join("。");
        }
    }

    // ---------------------------------------------------------------- 集計から除く直の時間(auto_time)
    /// 時間を自動で割り振って保存する。知らせの文
    pub fn split_times(&self, keys: &BTreeSet<Key>, work: &Work, rights: &Rights) -> Vec<String> {
        if keys.is_empty() {
            return Vec::new();
        }
        let given = self.entry_given(work, rights);
        keys.iter().filter_map(|key| self.split_one(key, &given).unwrap_or_else(|e| {
            log::error(AUTO, &format!("時間を自動で割り振れませんでした {}/{}/{}\n{e}", key.0, key.1, key.2));
            Some(format!("{} {} の時間を自動で割り振れませんでした: {e}", key.0, key.2))
        })).collect()
    }
    fn split_one(&self, key: &Key, given: &J) -> Done<Option<String>> {
        let mut given = given.clone();
        given["key"] = json!(key);
        let got = Screen::new(&self.store()?, &given, self.now().at)?.run("auto")?;
        let (go, (date, line, shift)) = (&got["go"], key);
        let span = |i: usize| go["span"][i].as_str().unwrap_or("");
        let pages = go["save"].as_array().map_or(&[][..], Vec::as_slice);
        for page in pages {
            self.save_grid(key, page["page"].as_i64().unwrap_or(1), &Grid::given(&page["state"]), None, false)?;
        }
        if !pages.is_empty() {
            logged(ROUTE, &format!("集計の作り直しに失敗しました key={date}/{line}/{shift}"), self.refresh_shift(key));
            log::info(AUTO, &format!("集計から除く直の時間を自動で割り振りました {date}/{line}/{shift} {}〜{} {}行", span(0), span(1), go["count"]));
        }
        Ok(go["note"].as_str().map(String::from))
    }
    /// 画面の中身を1ページとして手元DB へ
    pub fn save_grid(&self, key: &Key, number: i64, grid: &Grid, test: Option<bool>, by_screen: bool) -> Done<J> {
        self.save_sheet(&(key.0.clone(), key.1.clone(), key.2.clone(), number), &grid.to_page(number), test, by_screen)
    }
    /// 1ページを手元DB へ。ページの番号は `key` のもの
    pub fn save_sheet(&self, key: &PageKey, page: &checks::Page, test: Option<bool>, by_screen: bool) -> Done<J> {
        let mut head = json!({"report_date": key.0, "line": key.1, "shift": key.2, "page": key.3});
        HEAD.iter().zip(&page.head).for_each(|(name, t)| head[*name] = json!(t));
        let rows: Vec<J> = page.rows.iter().map(|r| {
            let mut row: serde_json::Map<String, J> = r.cells.iter().map(|(k, v)| (k.to_lowercase(), json!(v))).collect();
            row.insert("row_no".into(), json!(r.row_no));
            J::Object(row)
        }).collect();
        self.save_page(&json!({"head": head, "rows": rows, "test": test}), by_screen)
    }

    // ---------------------------------------------------------------- 前の直の始末(handover)
    pub(super) fn overdue_path(&self) -> String {
        self.conf.user.path().with_file_name("overdue_errors.json").display().to_string()
    }
    pub fn stop_codes(&self) -> BTreeSet<String> {
        self.masters.stops(&self.conf, &self.copier, false).codes()
    }
    fn left_behind(&self, current: &Key, admin: bool) -> Done<Vec<around::Left>> {
        around::left_behind(&self.store()?, current, admin, &self.stop_codes())
    }
    /// 前の直が残っていて、入力を止めるか
    pub fn gate(&self, current: &Key, admin: bool, read_only: bool) -> Done<Gate> {
        let left = self.left_behind(current, admin)?;
        around::write_overdue(&self.overdue_path(), &left, self.now().at.date());
        let started = !self.store()?.page_numbers(current)?.is_empty();
        Ok(Gate::decide(left, started, read_only))
    }
    /// 直せないまま引き継ぐ。だれが・何を残したまま引き継いだかを残す
    pub fn take_over(&self, current: &Key, worker: &str, admin: bool) -> Done<Gate> {
        let (left, mut taken) = (self.left_behind(current, admin)?, Vec::new());
        for one in left.iter().filter(|l| l.taken_by != worker || worker.is_empty()) {
            let (date, line, shift) = &one.key;
            let kept = self.hand("handover", json!({"date": date, "line": line, "shift": shift, "taken_by": worker, "findings": one.problems.join("\n")}));
            if logged(HANDOVER, &format!("引き継ぎを残せませんでした key={}", one.name()), kept).is_some() {
                taken.push(one);
            }
        }
        if !taken.is_empty() {
            let keep = || -> Done<()> {
                let (pressed, store) = (self.pressed_now(current, "", worker)?, self.store()?);
                let rows = taken.iter().map(|l| self.history_row(&store, &pressed, &l.key, l.pages, ("直せないまま引き継いだ", 0, &l.problems.join("\n")))).collect::<Done<Vec<_>>>()?;
                drop(store);
                self.add_history(rows).map(|_| ())
            };
            logged(HANDOVER, "引き継ぎを共有保存の履歴に残せませんでした", keep());
        }
        log::info(HANDOVER, &format!("引き継ぎました: {} ← {}", left.iter().map(around::Left::name).collect::<Vec<_>>().join("、"), if worker.is_empty() { "(名前なし)" } else { worker }));
        self.gate(current, admin, false)
    }

    // ---------------------------------------------------------------- 全ラインの集計の作り直し(rebuild_all)
    fn done_path(&self, line: &str) -> PathBuf {
        self.conf.backup_root().join(safe_line(line)).join(DONE_FILE)
    }
    fn stamp(&self) -> String {
        self.now().at.format("%Y-%m-%d %H:%M:%S").to_string()
    }
    /// 全ラインの PC に、集計の作り直しを頼む
    pub fn ask_rebuild(&self, start: NaiveDate, end: NaiveDate, by: &str) -> Done<J> {
        if !self.reachable() {
            return Err("控えの置き場所に届きません(設定・参照設定の「日報入力データの控えの置き場所」)".into());
        }
        let data = json!({"id": request_id(self.now().at), "start": start.to_string(), "end": end.to_string(), "by": by, "at": self.stamp()});
        put_text(&self.conf.backup_root().join(REQUEST_FILE), &dumps_indent(&data, 1))?;
        log::info(REBUILD, &format!("全ラインの集計の作り直しを頼みました {start}〜{end} ({by})"));
        Ok(data)
    }
    /// 頼んだことと、ラインごとに済んだか
    pub fn rebuild_told(&self) -> J {
        let asked = read_note(&self.conf.backup_root().join(REQUEST_FILE));
        let lines: Vec<J> = self.backup_lines().into_iter().map(|line| {
            let done = read_note(&self.done_path(&line)).filter(|d| asked.as_ref().is_some_and(|a| a["id"] == d["id"])).unwrap_or(J::Null);
            let or = |name: &str, plain: J| done.get(name).cloned().unwrap_or(plain);
            json!({"line": line, "done": !done.is_null(), "at": or("at", json!("")), "shifts": or("shifts", json!(0)), "error": or("error", json!(""))})
        }).collect();
        json!({"request": asked, "lines": lines})
    }
    /// 頼まれていれば、このラインの集計を作り直す
    fn rebuild_if_asked(&self, line: &str) {
        if !due(&mut held(&self.seen).asked_at, self.now().mono, ASKED_EVERY) || line.is_empty() || !self.reachable() {
            return;
        }
        let Some(asked) = read_note(&self.conf.backup_root().join(REQUEST_FILE)).filter(|a| a.as_object().is_some_and(|a| !a.is_empty())) else { return };
        let path = self.done_path(line);
        if read_note(&path).unwrap_or(J::Null)["id"] == asked["id"] {
            return;
        }
        let (shifts, error) = match self.rebuild_line(line, &asked) {
            Ok(n) => (n, String::new()),
            Err(e) => {
                log::error(REBUILD, &format!("頼まれた集計の作り直しに失敗しました\n{e}"));
                (json!(0), e)
            }
        };
        if let Err(e) = put_text(&path, &dumps_indent(&json!({"id": asked["id"], "at": self.stamp(), "shifts": shifts, "error": error}), 1)) {
            log::warn(REBUILD, &format!("作り直し済みの印を書けませんでした(次の回にやり直します): {e}"));
            held(&self.seen).asked_at = None;
            return;
        }
        log::info(REBUILD, &if error.is_empty() { format!("{line}: 頼まれた集計の作り直しをしました({shifts}直)") } else { format!("{line}: 頼まれた集計の作り直しに失敗しました: {error}") });
    }
    fn rebuild_line(&self, line: &str, asked: &J) -> Done<J> {
        let day = |name: &str| -> Done<NaiveDate> {
            let v = asked.get(name).ok_or_else(|| format!("'{name}'"))?;
            v.as_str().and_then(iso_date).ok_or_else(|| if v.is_string() { format!("Invalid isoformat string: {}", py_repr(v)) } else { "fromisoformat: argument must be str".into() })
        };
        let (start, end) = (day("start")?, day("end")?);
        self.masters.exclude(&self.conf, &self.copier, self.now().mono, true);
        let made = self.rebuild(start, end, Some(line))?;
        let keys = self.shifts_between(&self.store()?, start, end, Some(line))?;
        for note in self.settle(&keys, false)? {
            log::info(REBUILD, &format!("全ラインの作り直し: {note}"));
        }
        Ok(made["shifts"].clone())
    }

    // ---------------------------------------------------------------- 入力画面の要求に渡す物
    pub fn entry_given(&self, work: &Work, rights: &Rights) -> J {
        let stops = self.masters.stops(&self.conf, &self.copier, false);
        let rules = self.masters.exclude(&self.conf, &self.copier, self.now().mono, false);
        let reasons: Vec<J> = stops.reasons.iter().flatten().map(|r| json!([r.code, r.label])).collect();
        json!({"ctx": work.json(&self.conf, rights), "auto": {"workers": rules.workers, "teams": rules.teams, "roster": rules.roster}, "codes": stops.codes(), "known": stops.codes(), "others": stops.others(), "reasons": reasons,
            "factors": self.conf.get("time_split_factors")})
    }
}

/// 頼みごとの番号。ほかの頼みごとと違えばよい
fn request_id(at: NaiveDateTime) -> String {
    format!("{:.3}", at.and_utc().timestamp_micros() as f64 / 1e6)
}

/// 置いてある印。無ければ・読めなければ `None`
fn read_note(path: &Path) -> Option<J> {
    if !path.is_file() {
        return None;
    }
    let found = std::fs::read_to_string(path).map_err(|e| crate::pyos::open_text(&e, path)).and_then(|t| serde_json::from_str::<J>(&t).map_err(|e| e.to_string()));
    found.inspect_err(|e| log::warn(REBUILD, &format!("{} を読めませんでした: {e}", path.display()))).ok().filter(J::is_object)
}
