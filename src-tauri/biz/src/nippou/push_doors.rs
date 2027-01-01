//! 設定の画面の「共有へ保存」「月替わり」「集計の作り直し」と、進み具合。元: `app/routes/settings.py` `logic/push_scope.py`

use std::collections::BTreeSet;

use serde_json::{json, Value as J};

use super::agg_doors::span;
use super::desk::Copies;
use super::doors::{refuse, refuse_at, say, Out, Req, Way};
use super::entry::checks::{code_key, Finding, Report, PASS};
use super::entry::clock::date_text;
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::lots::day_of;
use super::master_doors::word;
use super::send::{oldest_first, roll_lines, Pressed, Roll, Sent, PUSH_ACTION};
use super::store::{page_text, Done, Key, PageKey, Store};
use super::work_doors::{recall_info, NAME};
use crate::line_names::label;
use crate::log;
use crate::pyjson::text_or_empty;
use crate::pynum::{py_int, strip};
use crate::templates::quote;

const CONFIRM_PAGES: usize = 100;
const PREVIOUS_HINT: &str = "前の直(過去分)は、赤い帯の「過去分を共有へ送る」から送れます(いまの直の途中には引っかかりません)";

pub(super) const WAYS: &[Way] = &[
    ("POST", "/api/settings/push", Nippou::push),
    ("GET", "/api/settings/push/plan", Nippou::push_plan),
    ("GET", "/api/progress", |me, _| Ok(say(200, &me.desk.jobs.json()))),
    ("GET", "/api/settings/import/progress", |me, _| Ok(say(200, &me.desk.jobs.json()))),
    ("POST", "/api/progress/stop", |me, _| {
        if !me.desk.jobs.request_stop() {
            return Ok(refuse(409, "not_stoppable", "いま止められる仕事は走っていません"));
        }
        button("push_stop", "", "");
        Ok(say(200, &json!({"ok": true, "message": "いまの束を送り終えたら止めます"})))
    }),
    ("GET", "/api/settings/rollover", |me, _| {
        let mut body = me.desk.month_now()?;
        (body["dir"], body["message"]) = (me.conf.monthly_dir().display().to_string().into(), body["reason"].clone());
        Ok(say(200, &body))
    }),
    ("POST", "/api/settings/rollover", Nippou::rollover),
    ("POST", "/api/settings/rebuild-summary", Nippou::rebuild_summary),
    ("GET", "/api/settings/rebuild-all", |me, _| Ok(say(200, &me.desk.rebuild_told()))),
    ("POST", "/api/settings/rebuild-all", Nippou::rebuild_all),
];

/// 送る範囲
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Current,
    Previous,
    All,
    Recalled,
}

impl Scope {
    fn read(text: &str) -> Self {
        match strip(text).to_lowercase().as_str() {
            "current" => Self::Current,
            "previous" => Self::Previous,
            "recalled" => Self::Recalled,
            _ => Self::All,
        }
    }
    fn key(self) -> &'static str {
        match self { Self::Current => "current", Self::Previous => "previous", Self::All => "all", Self::Recalled => "recalled" }
    }
    fn label(self) -> &'static str {
        match self { Self::Current => "いまの直", Self::Previous => "過去分", Self::All => "", Self::Recalled => "呼び出して直した直" }
    }
    /// 送る直。`None` は全部
    fn keys(self, pending: &[Key], mine: Option<&Key>) -> Option<Vec<Key>> {
        let mine = mine.filter(|_| self != Self::All)?;
        Some(oldest_first(pending.iter().cloned()).into_iter().filter(|k| (k == mine) == (self == Self::Current)).collect())
    }
}

fn shift_of(k: &PageKey) -> Key {
    (k.0.clone(), k.1.clone(), k.2.clone())
}
fn named((date, line, shift): &Key) -> String {
    format!("{date} {} {shift}", label(line, ""))
}
fn first_seen(keys: Vec<Key>) -> Vec<Key> {
    keys.into_iter().fold(Vec::new(), |mut out, k| {
        if !out.contains(&k) {
            out.push(k);
        }
        out
    })
}

/// 直すところの一覧の文
fn combined(blocked: &[Report]) -> String {
    let mut lines = vec![format!("保存できません。直すところが {}件あります", blocked.iter().map(|r| r.findings.len()).sum::<usize>())];
    for r in blocked {
        lines.push(format!("■ {}", r.key_text()));
        lines.extend(r.findings.iter().map(|f| format!("  ・{}", placed(f))));
    }
    lines.push(format!("※ 設備移動などで途中までのときは「{PASS}」で最終時間と休憩(60分)の不足だけ通せます(休憩の時刻の誤りは通せません)"));
    lines.join("\n")
}
fn placed(f: &Finding) -> String {
    let place = f.place();
    if place.is_empty() { f.message.clone() } else { format!("{place} {}", f.message) }
}

fn tally(sent: &[String], held: &[Report]) -> String {
    format!("過去分: 送った直 {}件 / エラーで残した直 {}件", sent.len(), held.len())
}
fn tally_lines(sent: &[String], held: &[Report]) -> Vec<String> {
    let mut lines = vec![tally(sent, held)];
    if !sent.is_empty() {
        lines.push(format!("  送った: {}", sent.join("、")));
    }
    if !held.is_empty() {
        lines.push("  エラーで残した(送っていません。手元に残り、赤い帯に出たままです):".into());
        for r in held {
            let more = if r.findings.len() > 1 { format!("(ほか{}件)", r.findings.len() - 1) } else { String::new() };
            lines.push(format!("  ■ {}: {}{more}", r.key_text(), r.findings.first().map_or_else(String::new, placed)));
        }
        lines.push("  ※ 直したら、同じ「過去分を共有へ送る」でもう一度押すと送れます(直せるのはその直の人か管理者です)".into());
    }
    lines
}

/// 送れた直(1ページでも送れなかった直は入れない)
fn sent_shifts(sent: &Sent) -> Vec<String> {
    let failed: BTreeSet<Key> = sent.failed.iter().map(|f| shift_of(&f.key)).collect();
    oldest_first(sent.succeeded.iter().map(shift_of)).iter().filter(|k| !failed.contains(k)).map(named).collect()
}

/// `2026-08` `2026年8月` `2026.8`
fn month_asked(raw: &str) -> Option<[i64; 2]> {
    let text = strip(raw).replace('年', "-").replace('月', "").replace('.', "-");
    let parts: Vec<&str> = text.split('-').filter(|p| !p.is_empty()).collect();
    let [year, month] = parts[..] else { return None };
    let (year, month) = (py_int(year)?, py_int(month)?);
    ((1..=12).contains(&month) && year >= 1900).then_some([year, month])
}

impl Nippou {
    fn has_previous(&self, store: &Store, mine: Option<&Key>) -> Done<bool> {
        Ok(Scope::Previous.keys(&store.unsent_shifts()?, mine).is_some_and(|k| !k.is_empty()))
    }

    fn push(&self, req: &Req) -> Out {
        let scope = Scope::read(&req.body().get("scope").map_or_else(String::new, text_or_empty));
        let recall = held(&self.work).recall.clone();
        if recall.active && scope != Scope::Recalled {
            log::info(NAME, &format!("呼出モード中のため断りました: {PUSH_ACTION}"));
            let info = recall_info(&recall);
            return Ok(say(422, &json!({"error": {"code": "recall_mode", "message": format!("{info} です。{PUSH_ACTION}の前に「最新のページに戻る」を押してください。")}, "can_return": true, "recall": info})));
        }
        let _watch = self.desk.jobs.watch("push");
        self.push_scope(req, scope)
    }

    fn push_scope(&self, req: &Req, mut scope: Scope) -> Out {
        let (store, body, work) = (req.store()?, req.body(), held(&self.work).clone());
        let (editor, r) = (work.editor(&self.rights), &work.recall);
        let skip = body.get("skip").and_then(J::as_str).is_some_and(|t| code_key(t) == code_key(PASS));
        let mut mine = self.current(req).map(|c| c.key).inspect_err(|e| log::error(NAME, &format!("いまの直を読めませんでした\n{e}"))).ok();
        let pending = store.unsent_shifts()?;
        let mut keys = if scope == Scope::Recalled {
            if !r.active {
                return Ok(refuse(409, "not_recalled", "呼び出している直がありません"));
            }
            let target = (r.date.clone(), r.line.clone(), r.shift.clone());
            if !pending.contains(&target) {
                return Ok(say(200, &json!({"message": "この直は共有へ送ってあります(直した中身も送り済み)", "scope": scope.key(), "held": [], "failed": 0})));
            }
            if editor {
                mine = Some(target.clone());
            }
            Some(vec![target])
        } else {
            if mine.is_none() {
                scope = Scope::All;
            }
            scope.keys(&pending, mine.as_ref())
        };
        let every: BTreeSet<Key> = keys.as_ref().unwrap_or(&pending).iter().cloned().collect();
        for note in self.desk.split_times(&every, &work, &self.rights) {
            log::info(NAME, &format!("共有へ保存: {note}"));
        }
        let asked = match &keys {
            Some(keys) => keys.clone(),
            None => first_seen(store.unsent_shifts()?),
        };
        let own = |k: &Key| editor || mine.as_ref().is_none_or(|m| m == k);
        let reports = self.desk.check_sending(&asked, editor, |k| skip && own(k))?;
        let (pressed, current) = self.pressed(req, &reports, &body.get("worker").map_or_else(String::new, text_or_empty), scope)?;
        let skipped: usize = reports.iter().map(|r| r.skipped.len()).sum();
        let (all, blocked): (Vec<J>, Vec<Report>) = (reports.iter().map(Report::json).collect(), reports.into_iter().filter(|r| !r.findings.is_empty()).collect());
        let sendable: Vec<Key> = keys.iter().flatten().filter(|k| !blocked.iter().any(|b| b.key == **k)).cloned().collect();
        if !blocked.is_empty() {
            let told = if scope.label().is_empty() { "まとめて" } else { scope.label() };
            if scope != Scope::Previous || sendable.is_empty() {
                log::info(NAME, &format!("共有への保存を断りました({told}): {}直に直すところがあります", blocked.len()));
                self.desk.keep_history(&|| self.desk.record_blocked(&pressed, &blocked).map(|_| ()));
                return self.push_refused(store, scope, mine.as_ref(), &own, &blocked, all);
            }
        }
        button("push_to_access", &self.own_line(), if scope.label().is_empty() { "まとめて" } else { scope.label() });
        if !blocked.is_empty() {
            log::info(NAME, &format!("前の直のうち{}直は直すところがあるので止め、{}直を送ります", blocked.len(), sendable.len()));
            self.desk.keep_history(&|| self.desk.record_blocked(&pressed, &blocked).map(|_| ()));
            keys = Some(sendable);
        }
        let held = blocked;
        let nothing = match &keys {
            Some(keys) => keys.is_empty(),
            None => store.unsent_shifts().is_ok_and(|p| p.is_empty()),
        };
        let sent = match self.desk.send(keys.as_deref()) {
            Ok(sent) => sent,
            Err(e) => {
                log::error(NAME, &format!("共有への保存で予期しないエラーが発生しました\n{e}"));
                return Ok(refuse(500, "push_failed", &format!("共有への保存中に予期しないエラーが発生しました: {e}")));
            }
        };
        let (shifts, count) = (sent_shifts(&sent), sent.succeeded.len());
        let mut lines = if scope == Scope::Previous && (!shifts.is_empty() || !held.is_empty() || !sent.failed.is_empty()) {
            tally_lines(&shifts, &held)
        } else if nothing && count == 0 && sent.failed.is_empty() {
            vec![self.nothing_text(store, scope, mine.as_ref())?]
        } else if scope.label().is_empty() {
            vec![format!("共有へ保存: {count}件")]
        } else {
            vec![format!("共有へ保存({}): {count}件", scope.label())]
        };
        if !sent.failed.is_empty() {
            lines.push(format!("失敗: {}件", sent.failed.len()));
            lines.extend(sent.failed.iter().map(|f| format!("  {}: {}", page_text(&f.key), f.error)));
        }
        if sent.stopped > 0 {
            lines.push(format!("中止しました: {}ページは未送信のまま残しています(次に「共有へ保存」を押すと続きから送ります)", sent.stopped));
        }
        lines.extend(Some(sent.warning.clone()).filter(|w| !w.is_empty()).into_iter().chain(sent.notices.iter().cloned()));
        if skipped > 0 {
            lines.push(format!("※ {skipped}件を「{PASS}」で通しました"));
        }
        let done = self.desk.after_push(&sent, Some(&|| self.desk.record_push(&pressed, &sent, &current).map(|_| ())));
        lines.extend(done.lines());
        let others: BTreeSet<&String> = sent.succeeded.iter().map(|k| &k.1).collect();
        lines.extend(others.into_iter().map(|l| self.desk.refusal(l)).filter(|t| !t.is_empty()));
        let (rolled, monthly) = done.roll_lines();
        lines.extend(rolled);
        let rolls: Vec<&J> = done.rolls.iter().map(|r| &r.0).collect();
        Ok(say(200, &json!({
            "review": self.review_after(store, scope, mine.as_ref(), &sent, &held), "sound_cue": if sent.failed.is_empty() && held.is_empty() { "pushed" } else { "" }, "scope": scope.key(),
            "held": held.iter().map(Report::json).collect::<Vec<_>>(), "sent_shifts": shifts, "skip_phrase": PASS, "succeeded": count, "failed": sent.failed.len(), "stopped": sent.stopped, "warning": sent.warning,
            "skipped": skipped, "rollover": rolls.first(), "rollovers": rolls, "second_output": {"daily": done.second.json(), "monthly": monthly.json()}, "standard_time": done.standard.json(), "message": lines.join("\n")})))
    }

    fn push_refused(&self, store: &Store, scope: Scope, mine: Option<&Key>, own: &dyn Fn(&Key) -> bool, blocked: &[Report], reports: Vec<J>) -> Out {
        let mut message = combined(blocked);
        if scope == Scope::Previous {
            message = format!("{}\n{message}", tally(&[], blocked));
        }
        if scope == Scope::Current && self.has_previous(store, mine)? {
            message += &format!("\n※ {PREVIOUS_HINT}");
        }
        let mut blockers = Vec::new();
        for r in blocked {
            let own = own(&r.key);
            for f in r.findings.iter().filter(|f| !own || !f.skippable) {
                let mut item = f.json();
                if !own && f.skippable {
                    item["message"] = format!("{}(前の直のぶんです。「設備移動のため保存」で通せるのは、その直の人か管理者だけです)", f.message).into();
                }
                item["where"] = strip(&format!("{} {}", r.key_text(), f.place())).into();
                item["at"] = json!({"report_date": r.key.0, "line": r.key.1, "shift": r.key.2, "page": f.page});
                blockers.push(item);
            }
        }
        Ok(say(422, &json!({"error": {"code": "check_failed", "message": message}, "scope": scope.key(), "reports": reports, "skip_phrase": PASS, "skippable_only": blockers.is_empty(), "skip_blockers": blockers})))
    }

    /// 「共有へ保存」を押した記録に残すこと
    fn pressed(&self, req: &Req, reports: &[Report], worker: &str, scope: Scope) -> Done<(Pressed, Key)> {
        let passed = if reports.iter().any(|r| !r.skipped.is_empty()) { PASS } else { "" };
        let via = [scope.label(), passed].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("・");
        let made = self.current(req).and_then(|c| Ok((self.desk.pressed_now(&c.key, &via, worker)?, c.key)));
        Ok(made.unwrap_or_else(|e| {
            log::error(NAME, &format!("共有保存の履歴: いまの直を読めませんでした\n{e}"));
            let none = Pressed { at: super::hand::iso(req.now), key_text: String::new(), by: String::new(), via };
            (none, (String::new(), self.own_line(), String::new()))
        }))
    }

    fn nothing_text(&self, store: &Store, scope: Scope, mine: Option<&Key>) -> Done<String> {
        Ok(match scope {
            Scope::Current => {
                let more = if self.has_previous(store, mine)? { format!("\n※ {PREVIOUS_HINT}") } else { String::new() };
                format!("いまの直は共有と同じ中身です ── 送るものはありませんでした{more}")
            }
            Scope::Previous => "共有へ出ていない過去分(前の直)はありません ── 送るものはありませんでした".into(),
            _ => "共有はいまの中身と同じです ── 送るものはありませんでした".into(),
        })
    }

    /// いまの直を全部送れたときに開く、実績の確認の画面
    fn review_after(&self, store: &Store, scope: Scope, mine: Option<&Key>, sent: &Sent, held: &[Report]) -> String {
        let Some(mine) = mine.filter(|_| scope == Scope::Current && sent.failed.is_empty() && sent.stopped == 0 && held.is_empty()) else { return String::new() };
        let ready = || -> Done<bool> { Ok(!store.page_numbers(mine)?.is_empty() && !store.unsent_shifts()?.contains(mine)) };
        let word = |t: &str| quote(t, b"_.-~ ").replace(' ', "+");
        match ready() {
            Ok(true) => format!("/graph/review?after=push&report_date={}&shift={}", word(&mine.0), word(&mine.2)),
            Ok(false) => String::new(),
            Err(e) => {
                log::error(NAME, &format!("共有へ保存のあとの確認画面: いまの直を読めませんでした\n{e}"));
                String::new()
            }
        }
    }

    fn push_plan(&self, req: &Req) -> Out {
        let scope = Scope::read(req.arg("scope"));
        let read = || -> Done<Vec<Key>> {
            let pending = req.store()?.unsent_shifts()?;
            let keys = scope.keys(&pending, self.current(req).ok().map(|c| c.key).as_ref());
            Ok(pending.into_iter().filter(|k| keys.as_ref().is_none_or(|all| all.contains(k))).collect())
        };
        let pages = match read() {
            Ok(pages) => pages,
            Err(e) => {
                log::error(NAME, &format!("共有へ保存の下見ができませんでした\n{e}"));
                return Ok(say(200, &json!({"pages": 0, "shifts": 0, "confirm_needed": false, "error": e})));
            }
        };
        let (n, shifts) = (pages.len(), pages.iter().collect::<BTreeSet<_>>().len());
        let days: BTreeSet<_> = pages.iter().filter_map(|k| day_of(&k.0)).collect();
        let shown = |d: Option<&chrono::NaiveDate>| d.map_or_else(String::new, |d| date_text(*d));
        let minutes = if n == 0 { 0 } else { ((n as f64 / 25.0 * 4.0 / 60.0).round_ties_even() as i64).max(1) };
        Ok(say(200, &json!({"pages": n, "shifts": shifts, "first_day": shown(days.first()), "last_day": shown(days.last()), "minutes": minutes, "confirm_needed": n >= CONFIRM_PAGES})))
    }

    // ---------------------------------------------------------------- 月替わり
    fn rollover(&self, req: &Req) -> Out {
        let asked = word(&req.body(), "month");
        let raw = strip(&asked);
        let month = month_asked(raw);
        if !raw.is_empty() && month.is_none() {
            return Ok(refuse_at(400, "bad_month", "月は 2026-08 のように入れてください", "month"));
        }
        button("month_rollover", "", if raw.is_empty() { "auto" } else { raw });
        let made: Done<Vec<Roll>> = match month {
            Some(month) => self.desk.redo_month(month).map(|(result, extra)| vec![(result, Some(extra))]),
            None => self.desk.months_left(false),
        };
        let rolls = match made {
            Ok(rolls) => rolls,
            Err(e) => {
                log::error(NAME, &format!("月替わりの書き出しに失敗しました\n{e}"));
                return Ok(refuse(500, "rollover_failed", &format!("書き出しに失敗しました: {e}")));
            }
        };
        let Some((last, _)) = rolls.last() else {
            let mut body = self.desk.month_idle()?;
            (body["second_output"], body["months"]) = (Copies::default().json(), json!([]));
            return Ok(say(200, &body));
        };
        let ((lines, monthly), mut body) = (roll_lines(&rolls), last.clone());
        body["months"] = rolls.iter().map(|r| r.0.clone()).collect();
        (body["second_output"], body["message"]) = (monthly.json(), lines.join("\n").into());
        Ok(say(200, &body))
    }

    // ---------------------------------------------------------------- 集計の作り直し
    fn rebuild_summary(&self, req: &Req) -> Out {
        let (start, end) = match span(&req.body()) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let line = self.own_line();
        button("rebuild_summary", &line, &format!("{start}~{end}"));
        let work = || -> Done<J> {
            self.desk.masters.exclude(&self.conf, &self.copier, self.desk.now().mono, true);
            let _busy = self.desk.running.begin("集計の作り直し");
            let made = self.desk.rebuild(start, end, Some(&line))?;
            let keys = self.desk.shifts_between(req.store()?, start, end, Some(&line))?;
            self.desk.settle(&keys, false)?.iter().for_each(|note| log::info(NAME, &format!("集計の作り直し: {note}")));
            Ok(made)
        };
        Ok(match work() {
            Ok(made) => say(200, &made),
            Err(e) => {
                log::error(NAME, &format!("集計の作り直しに失敗しました\n{e}"));
                refuse(500, "rebuild_failed", &format!("作り直しに失敗しました: {e}"))
            }
        })
    }

    fn rebuild_all(&self, req: &Req) -> Out {
        if !self.editor() {
            return Ok(refuse(403, "not_admin", "全ラインの作り直しは管理者だけが頼めます"));
        }
        let (start, end) = match span(&req.body()) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        button("rebuild_all", &self.own_line(), &format!("{start}~{end}"));
        let by = Some(held(&self.work).terminal_line.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| "管理者".into());
        if let Err(e) = self.desk.ask_rebuild(start, end, &by) {
            return Ok(refuse(503, "unreachable", &format!("頼めませんでした: {e}")));
        }
        let mut body = self.desk.rebuild_told();
        body["message"] = "頼みました。各ラインのPCが5分以内に作り直します(止まっているPCは次に起動したとき)。".into();
        Ok(say(200, &body))
    }
}
