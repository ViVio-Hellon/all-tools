//! 入力画面の要求を1つずつ受ける(元: `app/routes/entry.py`)
//!
//! 返すのは次のどれか。画面の状態(固定した直・呼出)が変わったら `ctx` に付ける
//! - `status` `body`: 画面へそのまま返す
//! - `go`: 断る理由が無い。保存・集計は呼んだ側が進め、済んだら `view` で画面の中身を聞く

use std::collections::{BTreeSet, HashMap};

use chrono::{NaiveDateTime, Timelike};
use serde_json::{json, Map, Value as J};

use super::around::{self, Anchor, Crossing, Gate, Spot, Standing};
use super::checks::{self, Ask, Page};
use super::clock::{date_text, Candidate, Clock};
use super::grid::{loose_int, row_of, toggle_mark, Grid, Shown, MARKS, ROWS};
use super::times::{self, problems, shift_limit, stamp, Problem};
use super::{factor, fill, spread, trim, STOPS};
use crate::line_names;
use crate::log;
use crate::nippou::lots::day_of;
use crate::nippou::rest;
use crate::nippou::shift::{chosen, ShiftRow};
use crate::nippou::store::{Done, Key, PageKey, Store, Which};
use crate::nippou::text;
use crate::pyjson::{py_repr, py_str, truthy};
use crate::pynum::{is_space, py_float, strip};

const NAME: &str = "nippou.app.routes.entry";
const LINE_GATE: &str = "この端末のラインがまだ決まっていないので、日報は打てません(保存もしません)。設定・管理者 →「この端末と配布」→「この端末のライン」で決めてください(管理者モード)。";

/// 呼び出した過去の直・前のページ
#[derive(Clone, Default)]
pub struct Recall {
    pub active: bool,
    pub date: String,
    pub line: String,
    pub shift: String,
    pub page: i64,
    pub was_current: bool,
}

/// この端末の、いまの状態
#[derive(Clone)]
pub struct Ctx {
    pub line: String,
    pub maru_sub: String,
    pub decided: bool,
    pub admin: bool,
    /// 直せる人(管理者モードか、アクセス権限の管理者)
    pub editor: bool,
    pub anchor: Anchor,
    pub recall: Recall,
}

impl Ctx {
    fn read(v: &J) -> Self {
        let (a, r) = (&v["anchor"], &v["recall"]);
        let t = |v: &J, name: &str| text(v, name).to_string();
        Self {
            line: t(v, "line"), maru_sub: t(v, "maru_sub"), decided: v["decided"] == true, admin: v["admin"] == true, editor: v["editor"] == true,
            anchor: Anchor::read(a),
            recall: Recall { active: r["active"] == true, date: t(r, "report_date"), line: t(r, "line"), shift: t(r, "shift"), page: r["page"].as_i64().unwrap_or(1), was_current: r["was_current"] == true },
        }
    }
    fn day_shift(&self) -> bool {
        ["バランサー", "中板", "トット"].contains(&self.line.as_str())
    }
    fn package_calc(&self) -> bool {
        ["機側", "NS1", "AIM"].contains(&self.line.as_str())
    }
    fn line_known(&self) -> bool {
        self.decided || self.recall.active
    }
}

/// 画面へ返すもの
pub enum Out {
    Reply(u16, J),
    Go(J),
}

pub type Body = Map<String, J>;

pub fn with(mut body: Body, pairs: &[(&str, J)]) -> J {
    pairs.iter().for_each(|(k, v)| { body.insert((*k).into(), v.clone()); });
    J::Object(body)
}

pub fn error(code: &str, message: &str) -> J {
    json!({"error": {"code": code, "message": message}})
}

pub fn error_at(code: &str, message: &str, field: &str) -> J {
    json!({"error": {"code": code, "message": message, "field": field}})
}

/// Python の `str(辞書.get(鍵, ""))`
pub fn said(v: &J, name: &str) -> String {
    v.get(name).map_or(String::new(), py_str)
}

pub struct Screen<'a> {
    pub store: &'a Store,
    pub given: &'a J,
    pub payload: &'a J,
    pub ctx: Ctx,
    pub clock: Clock,
    pub shifts: Vec<ShiftRow>,
    pub now: NaiveDateTime,
    codes: BTreeSet<String>,
    known: BTreeSet<String>,
    others: BTreeSet<String>,
    changed: Body,
    pressed: Vec<J>,
}

fn names(v: &J) -> BTreeSet<String> {
    v.as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect()
}

fn clock_of(shifts: &[ShiftRow], ctx: &Ctx) -> Clock {
    let clock = Clock::for_line(shifts, &ctx.line);
    let a = &ctx.anchor;
    match day_of(&a.date).filter(|_| a.filled() && a.line == ctx.line && clock.extra(&a.shift).is_some()) {
        Some(day) => clock.pinned(day, &a.shift),
        None => clock,
    }
}

impl<'a> Screen<'a> {
    pub fn new(store: &'a Store, given: &'a J, now: NaiveDateTime) -> Done<Self> {
        let (ctx, shifts) = (Ctx::read(&given["ctx"]), store.shift_rows()?);
        Ok(Self {
            clock: clock_of(&shifts, &ctx), codes: names(&given["codes"]), known: names(&given["known"]), others: names(&given["others"]),
            store, given, payload: &given["payload"], ctx, shifts, now, changed: Map::new(), pressed: Vec::new(),
        })
    }

    fn setting(&self, name: &str) -> i64 {
        self.given["settings"][name].as_i64().unwrap_or(0)
    }

    pub fn button(&mut self, name: &str, line: &str, extra: &str) {
        if self.given["ui"] == true {
            crate::nippou::entry_doors::button(name, line, extra);
        } else {
            self.pressed.push(json!([name, line, extra]));
        }
    }

    fn set_anchor(&mut self, anchor: Anchor) {
        self.changed.insert("anchor".into(), anchor.json());
        self.ctx.anchor = anchor;
    }

    fn clear_recall(&mut self) {
        self.changed.insert("recall".into(), J::Null);
        self.ctx.recall = Recall::default();
    }

    // ---------------------------------------------------------- いまの直
    /// 時計の(報告日・直)
    pub fn clock_key(&self) -> (String, String) {
        let day_shift = self.ctx.day_shift();
        (date_text(self.clock.today(self.now, day_shift)), self.clock.now(self.now, day_shift))
    }

    fn current_key(&self) -> Key {
        let (r, a) = (&self.ctx.recall, &self.ctx.anchor);
        if r.active {
            return (r.date.clone(), r.line.clone(), r.shift.clone());
        }
        if a.filled() && a.line == self.ctx.line {
            return (a.date.clone(), a.line.clone(), a.shift.clone());
        }
        let (date, shift) = self.clock_key();
        (date, self.ctx.line.clone(), shift)
    }

    fn latest(&self, key: &Key) -> Done<i64> {
        Ok(self.store.page_numbers(key)?.into_iter().max().unwrap_or(0))
    }

    /// 書き先の(報告日・ライン・直・ページ)
    pub fn target(&self) -> Done<PageKey> {
        let key = self.current_key();
        let page = if self.ctx.recall.active { self.ctx.recall.page } else { self.latest(&key)?.max(1) };
        Ok((key.0, key.1, key.2, page))
    }

    fn recall_is_this_shift(&self) -> bool {
        let (r, (date, shift)) = (&self.ctx.recall, self.clock_key());
        r.active && r.date == date && r.shift == shift && r.line == self.ctx.line
    }

    fn recall_is_other(&self) -> bool {
        self.ctx.recall.active && !self.recall_is_this_shift()
    }

    fn fixing_past(&self) -> bool {
        self.ctx.recall.active && self.ctx.editor
    }

    fn standing(&self) -> Standing {
        Standing::of(&self.ctx.anchor, &self.clock, self.now, self.setting("grace"))
    }

    pub fn read_only(&self) -> &'static str {
        if !self.ctx.editor && self.recall_is_other() {
            "recall"
        } else if !self.fixing_past() && self.standing().expired {
            "anchor"
        } else {
            ""
        }
    }

    /// 選べる直が2つ以上あるとき、その一覧
    fn pick(&self) -> Vec<Candidate> {
        if self.ctx.recall.active || self.ctx.anchor.filled() {
            return Vec::new();
        }
        let found = self.clock.candidates(self.now, self.ctx.day_shift());
        if found.len() > 1 { found } else { Vec::new() }
    }

    fn pick_view(pick: &[Candidate]) -> J {
        if pick.is_empty() {
            return json!({});
        }
        let labels: Vec<String> = pick.iter().map(Candidate::label).collect();
        json!({"message": format!("この時間は {} のどちらにもなれます。どちらの直ですか？", labels.join(" と ")),
            "choices": pick.iter().zip(&labels).map(|(c, label)| json!({"report_date": date_text(c.day), "shift": c.shift, "label": label})).collect::<Vec<_>>()})
    }

    /// 作業者が決まったときに、直を固定する
    fn anchor_on_worker(&mut self, grid: &Grid) {
        if self.ctx.recall.active || strip(grid.head("worker")).is_empty() || !self.pick().is_empty() || self.ctx.anchor.filled() && self.ctx.anchor.line == self.ctx.line {
            return;
        }
        let ((date, shift), line) = (self.clock_key(), self.ctx.line.clone());
        log::info(NAME, &format!("直を固定しました: {date} {line} {shift} (作業者が決まった時点)"));
        self.set_anchor(Anchor::start(&date, &line, &shift, self.now));
    }

    /// 直の名前 → 終わりの時刻
    fn ends(&self) -> Vec<(String, String)> {
        ["日勤", "1直", "2直", "3直"].into_iter().chain(self.clock.extras.iter().map(|e| e.name.as_str())).map(|name| (name.to_string(), self.clock.bounds_text(name).1)).collect()
    }

    fn end_text(&self, shift: &str) -> String {
        self.ends().into_iter().find(|(n, _)| n == shift).map_or(String::new(), |e| e.1)
    }

    /// 集計から除く作業者か(時間は自動で入る)
    pub fn time_locked(&self, worker: &str) -> bool {
        let auto = &self.given["auto"];
        let has = |list: &str, name: &str| auto[list].as_array().is_some_and(|a| a.iter().any(|v| v == name));
        strip(worker).split(|c| is_space(c) || "・,、/".contains(c)).filter(|n| !n.is_empty())
            .any(|n| has("workers", n) || auto["roster"][n].as_str().is_some_and(|team| !team.is_empty() && has("teams", team)))
    }

    // ---------------------------------------------------------- 計算
    fn limit(&self, line: &str, shift: &str) -> i64 {
        let rows: Vec<(String, String, String)> = chosen(&self.shifts, line).into_iter().map(|(k, r)| (k.into(), r.start.clone(), r.end.clone())).collect();
        shift_limit(&rows, shift, self.ctx.editor)
    }

    pub fn recalculate(&self, grid: &mut Grid, shift: &str) -> Done<Option<Problem>> {
        grid.recalculate(self.limit(&self.ctx.line, shift)).map_err(|e| format!("計算できません: {e:?}"))
    }

    fn bad_rows(&self, grid: &Grid, shift: &str) -> Vec<Problem> {
        problems(&grid.rows, self.limit(&self.ctx.line, shift))
    }

    pub fn load(&self, key: &PageKey) -> Done<Grid> {
        Ok(self.store.entry_page(key)?.map_or_else(Grid::empty, |p| Grid::from_page(&p)))
    }

    fn ask(&self, key: &Key, codes: &BTreeSet<String>, admin: bool) -> Ask<'static> {
        Ask { key: key.clone(), codes: codes.clone(), admin, skip: false, screen: None }
    }

    pub fn gate(&self, key: &Key, read_only: bool) -> Done<Gate> {
        let left = around::left_behind(self.store, key, self.ctx.editor, &self.known)?;
        around::write_overdue(text(self.given, "overdue"), &left, self.now.date());
        let started = !left.is_empty() && !self.store.page_numbers(key)?.is_empty();
        Ok(Gate::decide(left, started, read_only))
    }

    // ---------------------------------------------------------- 画面の中身
    fn ribbon(&self, page: i64, key: &Key) -> J {
        let (r, (_, clock_shift)) = (&self.ctx.recall, self.clock_key());
        let mut chips = Vec::new();
        if r.active && self.recall_is_this_shift() {
            chips.push(json!({"text": format!("第{}ページを直し中", r.page), "kind": "alert", "action": "back", "title": "押すと、このページを保存してから最新のページに戻ります",
                "confirm": format!("第{}ページを保存して、最新のページに戻ります。よろしいですか?", r.page)}));
        } else if r.active {
            chips.push(json!({"text": format!("過去データ {}", r.shift), "kind": "alert", "action": "back", "title": "押すと、過去データを閉じて、いまの直の入力に戻ります"}));
        }
        if self.ctx.admin {
            chips.push(json!({"text": "管理者", "kind": "ok", "action": "admin-off", "title": "押すと、管理者モードを終わります"}));
        }
        if !clock_shift.is_empty() && !key.2.is_empty() && clock_shift != key.2 {
            chips.push(json!({"text": format!("いま {clock_shift}"), "kind": "warn", "title": format!("時計は {clock_shift} です。画面に出ているのは {} のぶんです", key.2)}));
        }
        let unset = !self.ctx.line_known();
        let or = |t: &str| if t.is_empty() { "—".to_string() } else { t.to_string() };
        let titles = if unset { json!({"line": "この端末のラインが未設定です。決まるまで日報は打てません(設定・管理者 →「この端末と配布」で決めます)"}) } else { json!({}) };
        json!({"report_date": or(&key.0), "line": if unset { "未設定".into() } else { or(&self.label(&key.1)) }, "shift": or(&key.2), "page": if page == 0 { "—".into() } else { page.to_string() },
            "chips": chips, "warn": if unset { vec!["line"] } else { Vec::new() }, "titles": titles})
    }

    fn label(&self, line: &str) -> String {
        if line.is_empty() { String::new() } else { line_names::label(line, if line == self.ctx.line { &self.ctx.maru_sub } else { "" }) }
    }

    fn previous(&self, saved: &[(String, String, i64, bool)]) -> Done<J> {
        let (date, line, shift) = self.current_key();
        let told = self.given["told"].as_array().into_iter().flatten().any(|k| *k == json!([date, line, shift]));
        let day = self.clock.today(self.now, self.ctx.day_shift());
        let seen: Vec<(String, String)> = saved.iter().map(|(d, s, ..)| (d.clone(), s.clone())).collect();
        around::previous_notice(&line, &shift, day, &seen, |k| Ok(!self.store.page_numbers(k)?.is_empty()), told || self.ctx.recall.active)
    }

    fn saved(&self, line: &str) -> Done<Vec<(String, String, i64, bool)>> {
        Ok(self.store.saved_pages(line, Which::Newest)?.into_iter().map(|p| (p.report_date, p.shift, p.page, !p.dirty)).collect())
    }

    fn breaks(&self, grid: &Grid, key: &Key, page: i64) -> Done<Vec<J>> {
        let rules = checks::rules(&self.shifts, &self.ask(key, &BTreeSet::new(), false), false);
        let mut others = Vec::new();
        for saved in self.store.entry_pages(key)?.iter().filter(|p| p.page != page) {
            for row in &saved.rows {
                let found = rest::parse(row.get("break_range")).unwrap_or_default();
                if !found.is_empty() {
                    others.push((format!("{}ページ {}行目", saved.page, row.row_no), found));
                }
            }
        }
        Ok(grid.break_entries(rest::shift_window(&rules.start, &rules.latest_end()), &rules.shift, &others))
    }

    fn other_terminal(&self, key: &Key) -> J {
        let told = self.given["seen"].as_array().into_iter().flatten().find(|t| t["key"] == json!([key.0, key.1, key.2])).unwrap_or(&J::Null);
        around::other_terminal(told, &key.0, &key.2, self.ctx.recall.active, &self.clock, self.now)
    }

    /// 画面へ返す1枚(元: `_view`)
    pub fn view(&self, grid: &mut Grid, key: Option<&PageKey>, message: &str, problem: J) -> Done<Body> {
        let (date, line, shift, page) = match key {
            Some(key) => key.clone(),
            None => self.target()?,
        };
        let (ctx, key) = (&self.ctx, (date.clone(), line.clone(), shift.clone()));
        if let Some(kept) = self.store.entry_page(&(date.clone(), line.clone(), shift.clone(), page))?.filter(|_| factor::applies(&line)) {
            for (i, name) in [(4, "lot_count"), (5, "coefficient_lot_count")].into_iter().filter(|(i, _)| *i == 4 || factor::counts(&line)) {
                grid.header.insert(name.into(), kept.head.get(i).cloned().unwrap_or_default());
            }
        }
        let (bad, pages, reason) = (self.bad_rows(grid, &shift), self.store.page_numbers(&key)?, self.read_only());
        let shown = Shown {
            key: (&date, &line, &shift), page, page_count: pages.iter().copied().max().unwrap_or(0), pages: pages.clone(), recall: ctx.recall.active, recall_other: self.recall_is_other(), read_only: !reason.is_empty(),
            package_calc: ctx.package_calc(), message, others: &self.others, bad_rows: bad.len(),
        };
        let body = grid.view(&shown).map_err(|e| format!("計算できません: {e:?}"))?;
        let doubled = grid.duplicates();
        let doubled_text = if doubled.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = doubled.iter().map(|(lot, rows)| format!("{lot}({})", rows.iter().map(|n| format!("{n}行目")).collect::<Vec<_>>().join("・"))).collect();
            format!("LOTが重複しています: {}。同じページに同じロット№は打てません ── 直すまで保存(確定)も自動保存もできません。続きの行ならロット№を空けてください。", list.join("、"))
        };
        let unsent = self.store.unsent_shifts()?.into_iter().filter(|k| *k == key).count();
        let found = if pages.is_empty() { 0 } else { checks::run(self.store, &self.ask(&key, &self.known, false))?.findings.len() };
        let left = clock_of(&self.shifts, ctx).minutes_left(self.now, ctx.day_shift());
        let flow = around::flow(&around::Progress {
            worker: grid.head("worker"), rows: grid.used_rows(), pages: pages.len(), findings: found, unsent, recall: ctx.recall.active, left: (left >= 0).then_some(left), warn: self.setting("warn"),
        });
        let (saved, needs_line) = (self.saved(&line)?, !ctx.line_known());
        let previous = if line == self.current_key().1 { self.previous(&saved)? } else { self.previous(&self.saved(&self.current_key().1)?)? };
        let sheet = grid.to_page(page);
        let report = if pages.is_empty() { None } else { Some(checks::run(self.store, &Ask { screen: Some(&sheet), ..self.ask(&key, &self.codes, ctx.editor) })?).filter(|r| r.pages > 0) };
        let pick = if reason.is_empty() && !needs_line { self.pick() } else { Vec::new() };
        // 保存の前に確かめた「前の直」は、同じ返事の中では使い回す
        let handover = match &self.given["gate"] {
            known if reason.is_empty() && known["key"] == json!(key) => known["told"].clone(),
            _ if needs_line => Gate::default().json(),
            _ => self.gate(&key, !reason.is_empty())?.json(),
        };
        let backfill = match self.store.backfill_of(&(date.clone(), line.clone(), shift.clone(), page))?.filter(|_| ctx.recall.active) {
            Some([opened, terminal, note]) => json!({"stamp": around::backfill_text(&opened, &terminal, &note), "key": format!("{date} {} {shift} 第{page}ページ", line_names::label(&line, ""))}),
            None => J::Null,
        };
        let worker_missing = reason.is_empty() && !needs_line && !ctx.recall.active && strip(grid.head("worker")).is_empty();
        let out = with(body, &[
            ("break_entries", json!(self.breaks(grid, &key, page)?)),
            ("lot_duplicates", json!({"items": doubled.iter().map(|(lot, rows)| json!({"lot": lot, "rows": rows})).collect::<Vec<_>>(), "text": doubled_text})),
            ("time_problem", problem),
            ("bad_rows", json!(bad.iter().map(problem_json).collect::<Vec<_>>())),
            ("flow", flow),
            ("prev_shift", previous),
            ("backfill", backfill),
            ("ribbon", self.ribbon(page, &key)),
            ("shift_end", json!(self.end_text(&shift))),
            ("needs_line", json!(needs_line)),
            ("line_label", if needs_line { json!("未設定") } else { json!(self.label(&line)) }),
            ("needs_worker", json!(worker_missing || !pick.is_empty())),
            ("time_locked", json!(self.time_locked(grid.head("worker")))),
            ("shift_pick", Self::pick_view(&pick)),
            ("handover", handover),
            ("shift_times_note", json!(around::times_note(&self.shifts))),
            ("line_note", self.given["line_note"].clone()),
            ("anchor", ctx.anchor.json()),
            ("anchor_standing", self.standing().json()),
            ("read_only_reason", json!(reason)),
            ("sheets", around::sheets(&saved, &date, &line, &shift, page)),
            ("shift_findings", around::standing_findings(report.as_ref())),
            ("push_mark", around::push_mark(pages.len(), unsent, &self.store.pressed(&key)?, self.now)),
            ("other_terminal", self.other_terminal(&key)),
        ]);
        Ok(match out { J::Object(map) => map, _ => Map::new() })
    }

    // ---------------------------------------------------------- 画面と書き先
    fn opened(&self) -> Spot {
        match &self.payload["opened"] {
            J::Object(_) => opened_of(&self.payload["opened"]),
            _ => Spot::new("", "", 1),
        }
    }

    /// 画面に出ているページと書き先が違うとき、その中身
    pub fn mismatch(&self) -> Done<Option<J>> {
        let (opened, raw) = (self.opened(), &self.payload["opened"]);
        if !opened.filled() {
            return Ok(None);
        }
        let key = self.target()?;
        let (date, line, shift, page) = &key;
        let seen = match &raw["line"] {
            v if truthy(v) => strip(&py_str(v)).to_string(),
            _ => String::new(),
        };
        let mut differs = !seen.is_empty() && seen != *line;
        if self.ctx.recall.active {
            differs |= opened != Spot::new(date, shift, *page);
        } else if opened.same_shift(date, shift) {
            differs |= opened.page != *page;
        }
        let now = format!("{date} {shift} 第{page}ページ");
        let mut at = opened.json();
        at["line"] = json!(seen);
        let found = |message: String| Ok(Some(json!({"opened": at, "target": {"report_date": date, "line": line, "shift": shift, "page": page}, "message": message})));
        if differs {
            return found(format!("この画面は {} {} 第{}ページ を出していますが、書き先は {now} に変わっています。別のページへ書かないよう、保存しませんでした。画面を読み直してください(打ちかけは、出ているページを開き直して打ち直してください)", opened.date, opened.shift, opened.page));
        }
        let written = self.given["aside"].as_array().into_iter().flatten().find(|a| a["key"] == json!([date, line, shift, page])).and_then(|a| a["at"].as_f64());
        let loaded = match &raw["loaded"] {
            J::Number(n) => n.as_f64(),
            J::String(t) if !t.is_empty() => py_float(t),
            J::Bool(b) => Some(f64::from(*b)),
            _ => None,
        };
        if loaded.zip(written).is_some_and(|(l, w)| l < w) {
            return found(format!("{now} は、この画面を開いたあとに全停入力・取り込みなどで書き直されています。上書きしないよう、保存しませんでした。画面を読み直してください"));
        }
        Ok(None)
    }

    pub fn moved(found: J, silent: bool) -> Out {
        if silent {
            return Out::Reply(200, json!({"saved": false, "skipped": "画面のページと書き先が違うので保存しませんでした", "page_moved": found}));
        }
        let mut body = error("page_moved", text(&found, "message"));
        body["saved"] = json!(false);
        body["page_moved"] = found;
        Out::Reply(409, body)
    }

    /// 固定が外れて書き先が動いたとき、画面に出ているほうのページ
    pub fn screen_key(&self) -> Done<Option<PageKey>> {
        let opened = self.opened();
        if self.ctx.recall.active || !opened.filled() {
            return Ok(None);
        }
        let (date, line, shift, _) = self.target()?;
        Ok((!opened.same_shift(&date, &shift)).then_some((opened.date, line, opened.shift, opened.page)))
    }

    fn crossing(&self, (date, _, shift, page): &PageKey, current: (&str, &str)) -> Done<Crossing> {
        let latest = self.latest(&(current.0.into(), self.ctx.line.clone(), current.1.into()))?.max(1);
        let (current, r, opened) = (Spot::new(current.0, current.1, latest), &self.ctx.recall, self.opened());
        let same = |opened: Spot, current: Spot| Crossing { crossed: false, opened, current };
        Ok(if r.active {
            if r.was_current { Crossing::check(Spot::new(&r.date, &r.shift, r.page), current) } else { same(current.clone(), current) }
        } else if opened.filled() {
            Crossing::check(opened, current)
        } else {
            same(Spot::new(date, shift, *page), current)
        })
    }

    pub fn line_refusal(&self) -> Option<Out> {
        if !self.ctx.line_known() {
            return Some(Out::Reply(409, error("line_undecided", LINE_GATE)));
        }
        let pick = self.pick();
        (!pick.is_empty()).then(|| Out::Reply(409, error("shift_undecided", text(&Self::pick_view(&pick), "message"))))
    }

    // ---------------------------------------------------------- 要求
    fn stamp(&self, grid: &mut Grid) -> Done<Option<J>> {
        let asked = &self.payload["stamp"];
        let (which, row) = (said(asked, "which"), asked.get("row").and_then(loose_int).unwrap_or(0));
        if !asked.is_object() || !(1..=ROWS).contains(&row) {
            return Ok(None);
        }
        let (hour, minute, label) = match which.as_str() {
            "start" => ("KZ", "KH", "開始"),
            "end" | "shift_end" => ("SZ", "SH", "終了"),
            _ => return Ok(None),
        };
        let no = |message: String| Ok(Some(json!({"ok": false, "row": row, "which": which, "message": message})));
        let (h, m) = if which == "shift_end" {
            let shift = self.target()?.2;
            match self.end_text(&shift).split_once(':') {
                Some((h, m)) => (h.to_string(), m.to_string()),
                None => return no(format!("{shift}の終わりの時刻が分かりません。{row}行目の終了は打ってください。")),
            }
        } else if self.ctx.recall.active {
            return no(format!("前のページや過去の直を開いているあいだは、ダブルクリックでいまの時刻は入れません。{row}行目の{label}は打ってください。"));
        } else {
            stamp(self.now.hour(), self.now.minute())
        };
        grid.set(row, hour, &h);
        grid.set(row, minute, &m);
        Ok(Some(json!({"ok": true, "row": row, "which": which, "text": format!("{h}:{m}"), "message": ""})))
    }

    fn state(&mut self) -> Done<Out> {
        if let Some(found) = self.mismatch()? {
            return Ok(Self::moved(found, false));
        }
        let (key, mut grid) = (self.screen_key()?, Grid::parse(self.payload));
        self.anchor_on_worker(&grid);
        let (copied, filled) = grid.shortcuts(self.payload);
        let mut question = grid.weight_question(self.payload).map_err(|e| format!("計算できません: {e:?}"))?;
        if truthy(&self.payload["redo_weight"]) {
            for row in self.payload["redo_weight"].as_array().into_iter().flatten().filter_map(loose_int).filter(|r| (1..=ROWS).contains(r)) {
                grid.set(row, "WEI", "");
            }
            question = None;
        }
        let stamped = self.stamp(&mut grid)?;
        let shift = key.as_ref().map_or(self.target()?.2, |k| k.2.clone());
        let problem = self.recalculate(&mut grid, &shift)?;
        let carried = row_of(self.payload).map(|row| {
            let given: BTreeSet<i64> = self.payload["carried"].as_array().into_iter().flatten().filter_map(loose_int).filter(|r| (1..=ROWS).contains(r)).collect();
            grid.carry_end(row, &shift, &self.ends(), given)
        });
        let mut body = self.view(&mut grid, key.as_ref(), "", option_json(problem.as_ref()))?;
        let mut put = |name: &str, v: Option<J>| if let Some(v) = v { body.insert(name.into(), v); };
        put("carried", carried.map(|c| json!(c)));
        put("weight_ask", question);
        put("stamp", stamped);
        put("copied", copied);
        put("filled", (!filled.is_empty()).then(|| json!(filled)));
        Ok(Out::Reply(200, J::Object(body)))
    }

    fn check(&mut self) -> Done<Out> {
        let name = said(self.payload, "name");
        if !Grid::knows_check(&name) {
            return Ok(Out::Reply(400, error("bad_check", "そのチェックはありません")));
        }
        if let Some(found) = self.mismatch()? {
            return Ok(Self::moved(found, false));
        }
        let mut grid = Grid::parse(self.payload);
        grid.exclude(&name);
        self.button(&format!("exclusion:{name}"), &self.ctx.line.clone(), "");
        Ok(Out::Reply(200, J::Object(self.view(&mut grid, self.screen_key()?.as_ref(), "", J::Null)?)))
    }

    fn mark(&mut self) -> Done<Out> {
        let key = said(self.payload, "key");
        if !MARKS.iter().any(|m| m.0 == key) {
            return Ok(Out::Reply(400, error_at("bad_mark", "その印はありません", "key")));
        }
        let Some(row) = self.payload.get("row").and_then(loose_int).filter(|r| (1..=ROWS).contains(r)) else { return Ok(Out::Reply(400, error_at("bad_row", "行が分かりません", "row"))) };
        if let Some(found) = self.mismatch()? {
            return Ok(Self::moved(found, false));
        }
        let (sheet, mut grid) = (self.screen_key()?, Grid::parse(self.payload));
        let etc = toggle_mark(grid.value(row, "ET"), &key);
        grid.set(row, "ET", &etc);
        let shift = sheet.as_ref().map_or(self.target()?.2, |k| k.2.clone());
        let problem = self.recalculate(&mut grid, &shift)?;
        Ok(Out::Reply(200, J::Object(self.view(&mut grid, sheet.as_ref(), "", option_json(problem.as_ref()))?)))
    }

    /// 時間が自動で入る作業者のページは、時間と停止を保存したときのまま戻す
    fn keep_auto_times(&self, grid: &mut Grid) -> Done<()> {
        if !self.time_locked(grid.head("worker")) {
            return Ok(());
        }
        let mut key = self.target()?;
        let page = &self.payload["opened"]["page"];
        if truthy(page) {
            // 読めない番号のときは、戻さずに進む
            let Some(page) = loose_int(page) else { return Ok(()) };
            key.3 = page;
        }
        let saved = self.load(&key)?;
        for row in 1..=ROWS {
            for family in ["KZ", "KH", "SZ", "SH", "break_range"].into_iter().chain(STOPS.iter().flat_map(|(c, m)| [*c, *m])) {
                let text = saved.value(row, family).to_string();
                grid.set(row, family, &text);
            }
        }
        Ok(())
    }

    fn save(&mut self) -> Done<Out> {
        let p = self.payload;
        let draft = truthy(&p["draft"]);
        let silent = truthy(&p["silent"]) || draft;
        let mut grid = Grid::parse(p);
        self.keep_auto_times(&mut grid)?;
        // 直前の検査まで。何も打っていない画面の `view` は、書き先のページで返す
        let early = |body: Body, skipped: &str, message: &str| {
            if silent {
                Out::Reply(200, with(body, &[("saved", json!(false)), ("skipped", json!(skipped))]))
            } else {
                Out::Reply(409, with(body, &[("saved", json!(false)), ("message", json!(message))]))
            }
        };
        if !self.ctx.line_known() {
            return Ok(early(self.view(&mut grid, None, "", J::Null)?, "この端末のラインが決まっていないため保存しません", LINE_GATE));
        }
        if !self.pick().is_empty() {
            let body = self.view(&mut grid, None, "", J::Null)?;
            let message = body["shift_pick"]["message"].as_str().unwrap_or("先に直を選んでください").to_string();
            return Ok(early(body, "直がまだ決まっていないため保存しません", &message));
        }
        if let Some(found) = self.mismatch()? {
            log::warn(NAME, &format!("画面のページと書き先が違うので保存しませんでした {} → {} ({})", py_repr(&found["opened"]), py_repr(&found["target"]), if silent { "打ちかけ" } else { "押した保存" }));
            return Ok(Self::moved(found, silent));
        }
        self.anchor_on_worker(&grid);
        let mut key = self.target()?;
        let (mut current_date, mut current_shift) = self.clock_key();
        if self.ctx.anchor.filled() && self.ctx.anchor.line == key.1 && !self.ctx.recall.active {
            (current_date, current_shift) = (key.0.clone(), key.2.clone());
        }
        let crossing = self.crossing(&key, (&current_date, &current_shift))?;
        let choice = said(p, "shift_choice");
        if crossing.crossed {
            let chosen = crossing.chosen(&choice).filter(|_| !silent || draft).cloned();
            let Some(chosen) = chosen else {
                let o = &crossing.opened;
                let problem = self.recalculate(&mut grid, &o.shift)?;
                let body = self.view(&mut grid, Some(&(o.date.clone(), key.1, o.shift.clone(), o.page)), "", option_json(problem.as_ref()))?;
                let (status, extra) = if silent { (200, ("skipped", json!("直が変わったため自動保存を止めています"))) } else { (409, ("message", json!(crossing.message()))) };
                return Ok(Out::Reply(status, with(body, &[("saved", json!(false)), ("shift_changed", crossing.json()), extra])));
            };
            (key.0, key.2, key.3) = (chosen.date, chosen.shift, chosen.page);
            if choice == "current" && self.ctx.recall.active {
                self.clear_recall();
            }
            self.set_anchor(Anchor::start(&key.0, &key.1, &key.2, self.now));
            self.button("shift_changed", &key.1, &format!("{}→{} {} / 選んだのは {choice}", crossing.opened.label(), key.0, key.2));
        }
        let problem = option_json(self.recalculate(&mut grid, &key.2)?.as_ref());
        let shift: Key = (key.0.clone(), key.1.clone(), key.2.clone());
        let doubled: Vec<String> = grid.duplicates().into_iter().map(|d| d.0).collect();
        let refuse = |me: &Self, grid: &mut Grid, status: u16, message: &str, extra: &[(&str, J)]| -> Done<Out> {
            let body = me.view(grid, Some(&key), "", problem.clone())?;
            Ok(Out::Reply(status, with(body, &[&[("message", json!(message))][..], extra].concat())))
        };
        if !doubled.is_empty() {
            return refuse(self, &mut grid, 422, &format!("LOTが重複しています: {}", doubled.join(", ")), &[("duplicates", json!(doubled))]);
        }
        let bad = self.bad_rows(&grid, &key.2);
        if !bad.is_empty() && !silent {
            let message = format!("直すところがあるので保存できません。\n{}", messages(&bad));
            return refuse(self, &mut grid, 422, &message, &[("bad_rows", json!(bad.iter().map(problem_json).collect::<Vec<_>>()))]);
        }
        if self.ctx.recall.active && !self.ctx.editor && !crossing.crossed && (&key.0, &key.2) != (&current_date, &current_shift) {
            return refuse(self, &mut grid, 403, "他の直のデータです。管理者モードで開いてください。", &[]);
        }
        let standing = self.standing();
        if standing.expired && !draft && !(crossing.crossed && !choice.is_empty()) && !self.fixing_past() {
            log::info(NAME, &format!("終わった直への保存を断りました key=('{}', '{}')", key.0, key.2));
            return refuse(self, &mut grid, 403, &standing.message, &[("anchor_standing", standing.json())]);
        }
        if silent && !draft {
            let waited = self.given["ctx"]["last_autosave"].as_str().and_then(crate::pytime::iso_datetime).map(|t| (self.now - t).num_microseconds().unwrap_or(0) as f64 / 1e6);
            let r = &self.ctx.recall;
            let why = if r.active && (&r.date, &r.shift) != (&current_date, &current_shift) {
                "他の直のデータを開いているため自動保存しません".into()
            } else {
                waited.filter(|w| *w < self.setting("autosave") as f64).map_or(String::new(), |w| format!("前回の自動保存から{}秒しか経っていません", w as i64))
            };
            if !why.is_empty() {
                let body = self.view(&mut grid, Some(&key), "", problem)?;
                return Ok(Out::Reply(200, with(body, &[("saved", json!(false)), ("skipped", json!(why))])));
            }
        }
        let mut told = J::Null;
        if !silent {
            let gate = self.gate(&shift, false)?;
            told = json!({"key": shift, "told": gate.json()});
            if gate.blocked {
                log::info(NAME, &format!("前の直が片付いていないので保存を止めました key={} 残={}", named(&key), gate.left.len()));
                let message = gate.message();
                return refuse(self, &mut grid, 422, &message, &[("handover", gate.json()), ("error", error("handover_required", &message)["error"].clone())]);
            }
            let report = checks::run_for_save(self.store, &self.ask(&shift, &self.known, self.ctx.editor), &grid.to_page(key.3))?;
            if !report.findings.is_empty() {
                log::info(NAME, &format!("保存前チェックで止めました key={} 件数={}", named(&key), report.findings.len()));
                return refuse(self, &mut grid, 422, &format!("保存できません。\n{}", places(&report)), &[("check_findings", report.json()["findings"].clone()), ("sound", report.json()["sound"].clone())]);
            }
        }
        if !grid.has_anything() && !self.store.page_numbers(&shift)?.contains(&key.3) {
            let body = self.view(&mut grid, Some(&key), "", problem)?;
            if silent {
                return Ok(Out::Reply(200, with(body, &[("saved", json!(false)), ("skipped", json!("まだ1行も打っていないので保存していません"))])));
            }
            let message = "まだ1行も打っていません。1行でも打ってから保存してください";
            log::info(NAME, &format!("空の紙は作りません key={}", named(&key)));
            return Ok(Out::Reply(422, with(body, &[("saved", json!(false)), ("message", json!(message)), ("error", error("empty_sheet", message)["error"].clone())])));
        }
        Ok(Out::Go(json!({"state": grid_json(&grid), "key": key, "problem": problem, "current": [current_date, current_shift], "gate": told})))
    }

    fn new_page(&mut self) -> Done<Out> {
        if let Some(out) = self.line_refusal() {
            return Ok(out);
        }
        let r = &self.ctx.recall;
        if r.active {
            let mut body = error("recall_mode", &format!("呼出中: {} / {} / {} / ページ{} です。新しいページを出すの前に「最新のページに戻る」を押してください。", r.date, line_names::label(&r.line, ""), r.shift, r.page));
            body["can_return"] = json!(true);
            return Ok(Out::Reply(422, body));
        }
        let key = self.target()?;
        if let Some(found) = self.mismatch()? {
            log::warn(NAME, &format!("画面のページと書き先が違うので発行しませんでした {} → {}", py_repr(&found["opened"]), py_repr(&found["target"])));
            return Ok(Self::moved(found, false));
        }
        let (date, shift) = self.clock_key();
        let crossing = self.crossing(&key, (&date, &shift))?;
        if crossing.crossed {
            let mut body = error("shift_changed", &format!("{}\n先に「保存(確定)」を押して、どちらの直に入れるかを決めてください。", crossing.message()));
            body["shift_changed"] = crossing.json();
            return Ok(Out::Reply(409, body));
        }
        let mut grid = Grid::parse(self.payload);
        let problem = option_json(self.recalculate(&mut grid, &key.2)?.as_ref());
        let check = grid.new_page_check();
        if !check.ready() {
            let mut body = error("page_not_full", &check.refusal);
            body["used_rows"] = json!(check.used);
            return Ok(Out::Reply(422, body));
        }
        let whole = |me: &Self, grid: &mut Grid| me.view(grid, None, "", problem.clone());
        let bad = self.bad_rows(&grid, &key.2);
        if !bad.is_empty() {
            let message = format!("直すところがあるので、新しいページを出せません。\n{}", messages(&bad));
            return Ok(Out::Reply(422, with(whole(self, &mut grid)?, &[("message", json!(message)), ("error", error("bad_rows", &message)["error"].clone())])));
        }
        let doubled: Vec<String> = grid.duplicates().into_iter().map(|d| d.0).collect();
        if !doubled.is_empty() {
            return Ok(Out::Reply(422, with(whole(self, &mut grid)?, &[("message", json!(format!("LOTが重複しています: {}", doubled.join(", ")))), ("duplicates", json!(doubled))])));
        }
        let many = super::grid::new_page_warning(key.3);
        let questions: Vec<String> = [check.gap_question(), many.clone()].into_iter().filter(|q| !q.is_empty()).collect();
        if !questions.is_empty() && !truthy(&self.payload["confirm"]) {
            let mut body = error(if many.is_empty() { "page_gaps" } else { "many_pages" }, &questions.join("\n\n"));
            body["needs_confirm"] = json!(true);
            body["page"] = json!(key.3);
            body["gaps"] = json!(check.gaps);
            return Ok(Out::Reply(422, body));
        }
        let of: Key = (key.0.clone(), key.1.clone(), key.2.clone());
        let gate = self.gate(&of, false)?;
        if gate.blocked {
            let message = gate.message();
            return Ok(Out::Reply(422, with(whole(self, &mut grid)?, &[("message", json!(message)), ("handover", gate.json()), ("error", error("handover_required", &message)["error"].clone())])));
        }
        let report = checks::run_for_save(self.store, &self.ask(&of, &self.known, self.ctx.editor), &grid.to_page(key.3))?;
        if !report.findings.is_empty() {
            let mut body = whole(self, &mut grid)?;
            super::grid::guide_after(&mut body["page_guide"], report.findings.len());
            log::info(NAME, &format!("新規発行を止めました key={} 件数={}", named(&key), report.findings.len()));
            return Ok(Out::Reply(422, with(body, &[("message", json!(format!("直すところがあるので、新しいページを出せません。\n{}", places(&report)))), ("check_findings", report.json()["findings"].clone()), ("sound", report.json()["sound"].clone())])));
        }
        Ok(Out::Go(json!({"state": grid_json(&grid), "key": key})))
    }

    fn pick_shift(&mut self) -> Done<Out> {
        let (date, shift) = (said(self.payload, "report_date"), said(self.payload, "shift"));
        let pick = self.pick();
        if pick.is_empty() {
            return Ok(Out::Reply(409, json!({"message": "直はもう決まっています。画面を読み直してください", "next": "/"})));
        }
        if let Some(c) = pick.iter().find(|c| date_text(c.day) == date && c.shift == shift) {
            let (line, label) = (self.ctx.line.clone(), c.label());
            self.set_anchor(Anchor::start(&date, &line, &shift, self.now));
            self.button("pick_shift", &line, &format!("{date}/{label}"));
            log::info(NAME, &format!("直を選んで固定しました: {date} {line} {label}"));
            return Ok(Out::Reply(200, json!({"message": format!("{date} {label} を始めます。作業者を選んでください"), "report_date": date, "shift": shift, "next": "/"})));
        }
        let mut body = Self::pick_view(&pick);
        body["message"] = json!(format!("いまは {} から選んでください(時刻が進んで、選べる直が変わりました)", pick.iter().map(Candidate::label).collect::<Vec<_>>().join(" / ")));
        Ok(Out::Reply(409, body))
    }

    /// 固定と呼出を外して、次の直を始める。呼出で変わっていたラインは、この端末のラインに戻る
    fn start_next(&mut self) -> Done<Out> {
        let before = self.ctx.anchor.clone();
        self.set_anchor(Anchor::default());
        if self.ctx.recall.active {
            self.clear_recall();
            let back = &self.given["ctx"];
            (self.ctx.line, self.ctx.maru_sub) = (text(back, "terminal_line").into(), text(back, "terminal_maru_sub").into());
            self.changed.insert("return_line".into(), json!(true));
        }
        self.button("start_next_shift", &self.ctx.line.clone(), &format!("{}/{}", before.date, before.shift));
        self.clock = clock_of(&self.shifts, &self.ctx);
        let (date, line, shift) = self.current_key();
        Ok(Out::Reply(200, json!({"message": format!("{date} {shift} を始めます。作業者を選んでください"), "report_date": date, "line": line, "shift": shift, "next": "/"})))
    }

    fn handover(&mut self) -> Done<Out> {
        let key = self.current_key();
        let saved = self.load(&(key.0.clone(), key.1.clone(), key.2.clone(), self.latest(&key)?.max(1)))?;
        let typed = match &self.payload["worker"] {
            v if truthy(v) => strip(&py_str(v)).to_string(),
            _ => String::new(),
        };
        let worker = if typed.is_empty() { strip(saved.head("worker")).to_string() } else { typed };
        if worker.is_empty() {
            return Ok(Out::Reply(422, error("no_worker", "先に「作業者を選ぶ」で、この直の作業者を決めてください。\n引き継ぎには、引き継いだ人の名前が要ります。")));
        }
        let before = self.gate(&key, false)?;
        if before.left.is_empty() {
            return Ok(Out::Reply(200, json!({"message": "引き継ぐものはありません", "handover": before.json()})));
        }
        Ok(Out::Go(json!({"worker": worker, "key": key, "count": before.left.len()})))
    }

    fn told_previous(&mut self) -> Done<Out> {
        let (date, line, shift) = self.current_key();
        if self.given["ui"] == true {
            log::info("nippou.prev_shift", &format!("前直の警告を知らせ済みにしました: {date} {line} {shift}"));
        }
        self.button("prev_shift_ack", &line, &format!("{date}/{shift}"));
        self.changed.insert("told".into(), json!([date, line, shift]));
        Ok(Out::Reply(200, json!({"acknowledged": true})))
    }

    fn shift_key(&self) -> Done<Out> {
        let (date, line, shift, page) = self.target()?;
        let key = (date.clone(), line.clone(), shift.clone());
        let q = self.payload;
        let crossing = Crossing::check(opened_of(&json!({"report_date": said(q, "report_date"), "shift": said(q, "shift"), "page": q.get("page").map_or("1".into(), py_str)})), Spot::new(&date, &shift, page));
        Ok(Out::Reply(200, json!({"report_date": date, "line": line, "shift": shift, "page": page, "recall": self.ctx.recall.active, "admin": self.ctx.editor, "ribbon": self.ribbon(page, &key), "shift_changed": crossing.json(),
            "anchor": self.ctx.anchor.json(), "anchor_standing": self.standing().json(), "other_terminal": self.other_terminal(&key)})))
    }

    fn verify(&mut self) -> Done<Out> {
        let (mut date, line, mut shift, page) = self.target()?;
        let p = self.payload;
        for (name, cell) in [("report_date", &mut date), ("shift", &mut shift)] {
            if truthy(&p[name]) {
                *cell = py_str(&p[name]);
            }
        }
        let opened = self.opened();
        let screen: Option<Page> = (p["rows"].is_object() && (!opened.filled() || opened == Spot::new(&date, &shift, page))).then(|| Grid::parse(p).to_page(page));
        self.button("entry_check", &line, &format!("{date}/{shift}"));
        let report = checks::run(self.store, &Ask { screen: screen.as_ref(), ..self.ask(&(date.clone(), line, shift.clone()), &self.known, self.ctx.editor) })?;
        let mut body = report.json();
        if report.pages == 0 {
            body["message"] = json!(format!("{date} {shift} は、まだ1ページも保存されていません。保存してから確かめてください"));
        }
        let (clock_date, clock_shift) = self.clock_key();
        if !clock_shift.is_empty() && (&clock_date, &clock_shift) != (&date, &shift) {
            body["message"] = json!(format!("{}\n── これは開いている過去データ({date} {shift})のぶんです。いまは {clock_date} {clock_shift} です。", text(&body, "message")));
            body["other_shift"] = json!({"report_date": clock_date, "shift": clock_shift});
        }
        Ok(Out::Reply(200, body))
    }

    /// 画面を開いたとき。保存した中身(無ければ前のページの終わり)から
    fn open(&self) -> Done<Out> {
        let key = self.target()?;
        let mut grid = self.load(&key)?;
        if key.3 > 1 && self.read_only().is_empty() {
            if let Some(before) = self.store.entry_page(&(key.0.clone(), key.1.clone(), key.2.clone(), key.3 - 1))? {
                grid.carry_from(&Grid::from_page(&before), &key.2, &self.ends());
            }
        }
        Ok(Out::Reply(200, J::Object(self.view(&mut grid, None, "", J::Null)?)))
    }

    /// 済んだあとの画面
    fn after(&self) -> Done<Out> {
        let asked = &self.given["after"];
        let (mut grid, key) = (Grid::given(&asked["state"]), page_key(&asked["key"]));
        Ok(Out::Reply(200, J::Object(self.view(&mut grid, key.as_ref(), text(asked, "message"), asked["problem"].clone())?)))
    }

    fn distribute(&mut self, lot: bool) -> Done<Out> {
        if self.given["buttons"][if lot { "lot" } else { "shift" }] != true {
            let name = if lot { "LOTで時間を割り振る" } else { "時間を割り振る" };
            return Ok(Out::Reply(403, error("time_split_off", &format!("「{name}」はこの端末では使わない設定です(設定・管理者の「この端末と配布」の面の「時間を割り振る」で変えられます。管理者パスワードが要ります)"))));
        }
        if let Some(out) = self.line_refusal() {
            return Ok(out);
        }
        if let Some(found) = self.mismatch()? {
            return Ok(Self::moved(found, false));
        }
        let reason = self.read_only();
        if !reason.is_empty() {
            return Ok(Out::Reply(403, error("read_only", reason)));
        }
        spread::run(self, lot, self.screen_key()?)
    }

    pub fn run(mut self, act: &str) -> Done<J> {
        let out = match act {
            "open" => self.open(),
            "view" => self.after(),
            "state" => self.state(),
            "check" => self.check(),
            "mark" => self.mark(),
            "save" => self.save(),
            "newpage" => self.new_page(),
            "pick-shift" => self.pick_shift(),
            "start-next" => self.start_next(),
            "handover" => self.handover(),
            "prev-shift-ack" => self.told_previous(),
            "key" => self.shift_key(),
            "verify" => self.verify(),
            "distribute-times" => self.distribute(false),
            "distribute-lot" => self.distribute(true),
            "lot" => fill::lookup(&mut self),
            "all-stop" => fill::all_stop(&mut self),
            "frequent" => Ok(Out::Go(json!(self.store.frequent_stops(&self.current_key().1, &names(&self.given["texts"]))?))),
            "auto" => spread::auto(&self).map(Out::Go),
            "ribbon" => {
                let key = self.current_key();
                let page = if self.ctx.recall.active { self.ctx.recall.page } else { self.latest(&key)?.max(1) };
                Ok(Out::Go(self.ribbon(page, &key)))
            }
            other => Err(format!("知らない画面の仕事です: {other}")),
        }?;
        let mut answer = match out {
            Out::Reply(status, body) => json!({"status": status, "body": body}),
            Out::Go(go) => json!({"go": go}),
        };
        if !self.changed.is_empty() {
            answer["ctx"] = J::Object(self.changed);
        }
        if !self.pressed.is_empty() {
            answer["pressed"] = json!(self.pressed);
        }
        Ok(answer)
    }
}

fn opened_of(raw: &J) -> Spot {
    let page = match raw.get("page") {
        Some(v) if truthy(v) => loose_int(v).unwrap_or(1),
        _ => 1,
    };
    Spot::new(&said(raw, "report_date"), &said(raw, "shift"), page.max(1))
}

pub fn page_key(v: &J) -> Option<PageKey> {
    let t = |i: usize| v[i].as_str().map(String::from);
    Some((t(0)?, t(1)?, t(2)?, v[3].as_i64()?))
}

pub fn problem_json(p: &Problem) -> J {
    json!({"row": p.row, "reason": p.reason, "message": p.message, "field": p.field, "sound": p.reason == "negative_time"})
}

pub fn option_json(p: Option<&Problem>) -> J {
    p.map_or(J::Null, problem_json)
}

fn messages(bad: &[times::Problem]) -> String {
    bad.iter().map(|b| b.message.as_str()).collect::<Vec<_>>().join("\n")
}

fn places(report: &checks::Report) -> String {
    report.findings.iter().map(|f| strip(&format!("{} {}", f.place(), f.message)).to_string()).collect::<Vec<_>>().join("\n")
}

/// ログに書く鍵
fn named((date, line, shift, page): &PageKey) -> String {
    format!("('{date}', '{line}', '{shift}', {page})")
}

/// 画面の中身を、受け渡しの形で
pub fn grid_json(grid: &Grid) -> J {
    let rows: HashMap<String, &super::Fields> = grid.rows.iter().map(|(r, v)| (r.to_string(), v)).collect();
    json!({"rows": rows, "header": grid.header, "day_shift": grid.day_shift, "checks": grid.checks})
}

/// どれかを打ってあるか
pub fn typed(values: &super::Fields, families: &[&str]) -> bool {
    families.iter().any(|f| !trim(values, f).is_empty())
}
