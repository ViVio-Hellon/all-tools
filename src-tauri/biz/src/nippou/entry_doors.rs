//! 日報入力・作業者・全停入力の道。断りと計算は `entry/`、保存のあとの流れは `desk.rs`。元: `app/routes/entry.py` `app/routes/staff.py`

use std::collections::BTreeSet;
use std::sync::LazyLock;

use minijinja::value::Value;
use minijinja::Environment;
use serde_json::{json, Map, Value as J};

use super::doors::{refuse, say, Out, Req, Way};
use super::entry::around::Anchor;
use super::entry::factor;
use super::entry::grid::Grid;
use super::entry::screen::{page_key, said, Recall, Screen};
use super::front::{held, Nippou};
use super::gw::WAIT;
use super::store::{Done, Key, PageKey, Store};
use super::work::terminal_line_note;
use crate::distribution;
use crate::http::Answer;
use crate::line_names::{self, LINE_NAMES};
use crate::log;
use crate::pyjson::{py_str, truthy};
use crate::pynum::strip;
use crate::user_settings;

const ENTRY: &str = "nippou.app.routes.entry";
const STAFF: &str = "nippou.app.routes.staff";
/// 直の終わりのゆとり・終わりの知らせ(分)、自動保存の間(秒)
pub(super) const GRACE: i64 = 0;
const AUTOSAVE: i64 = 60;
const TEAMS: [&str; 6] = ["A", "B", "C", "D", "昼", "丸"];

/// 画面の動かない中身(列・見出し・案内・打てる字)
pub(super) static TEXTS: LazyLock<J> = LazyLock::new(|| serde_json::from_str(include_str!("../texts/nippou_entry.json")).unwrap_or_default());

pub(super) const WAYS: &[Way] = &[
    ("GET", "/", Nippou::entry_page),
    ("GET", "/api/shift/key", Nippou::shift_key),
    ("POST", "/api/entry/state", |me, req| me.asked(req, "state")),
    ("POST", "/api/entry/check", |me, req| me.asked(req, "check")),
    ("POST", "/api/entry/mark", |me, req| me.asked(req, "mark")),
    ("POST", "/api/entry/verify", |me, req| me.asked(req, "verify")),
    ("POST", "/api/entry/pick-shift", |me, req| me.asked(req, "pick-shift")),
    ("POST", "/api/entry/start-next", |me, req| me.asked(req, "start-next")),
    ("POST", "/api/entry/prev-shift-ack", |me, req| me.asked(req, "prev-shift-ack")),
    ("POST", "/api/entry/lot", Nippou::entry_lot),
    ("POST", "/api/entry/save", Nippou::entry_save),
    ("POST", "/api/entry/newpage", Nippou::entry_new_page),
    ("POST", "/api/entry/distribute-times", |me, req| me.entry_distribute(req, false)),
    ("POST", "/api/entry/distribute-lot", |me, req| me.entry_distribute(req, true)),
    ("POST", "/api/entry/handover", Nippou::entry_handover),
    ("POST", "/api/entry/close", Nippou::entry_close),
    ("POST", "/api/entry/line", Nippou::entry_line),
    ("GET", "/api/staff/members", Nippou::staff_members),
    ("POST", "/api/staff/preselect", Nippou::staff_preselect),
    ("POST", "/api/staff/apply", Nippou::staff_apply),
    ("GET", "/api/formstop/reasons", Nippou::stop_reasons),
    ("POST", "/api/formstop/execute", Nippou::all_stop),
];

/// 欄ごとの決まりを型紙へ渡す
pub(super) fn add_functions(env: &mut Environment<'static>) {
    for (name, key) in [("input_attrs", "input_attrs"), ("enter_attrs", "enter_attrs")] {
        env.add_function(name, move |family: String| -> Value {
            let pairs = TEXTS[key][family.as_str()].as_array().into_iter().flatten();
            Value::from_serialize(pairs.map(|p| (py_str(&p[0]), p[1].clone())).collect::<Map<String, J>>())
        });
    }
    env.add_function("input_hint", |family: String| TEXTS["hints"][family.as_str()].as_str().unwrap_or("").to_string());
}

pub(super) fn button(name: &str, line: &str, extra: &str) {
    log::info("nippou.ui", &format!("button_click name={name} line={line} {extra}"));
}

/// 断りも中身も、そのまま画面へ
fn told_answer(told: &J) -> Answer {
    say(told["status"].as_u64().map_or(500, |s| s as u16), &told["body"])
}

fn on(v: &J) -> bool {
    v.as_str().map_or_else(|| truthy(v), |t| ["1", "true", "on", "yes"].contains(&strip(t).to_lowercase().as_str()))
}

fn shift_of(key: &PageKey) -> Key {
    (key.0.clone(), key.1.clone(), key.2.clone())
}
fn slashed((date, line, shift): &Key) -> String {
    format!("{date}/{line}/{shift}")
}
fn named((date, line, shift, page): &PageKey) -> String {
    format!("('{date}', '{line}', '{shift}', {page})")
}
fn names(v: Option<&J>) -> Vec<String> {
    v.and_then(J::as_array).into_iter().flatten().map(py_str).collect()
}
/// 空白で区切った作業者
fn split_worker(text: &str) -> Vec<String> {
    text.replace('\u{3000}', " ").split(' ').filter(|p| !p.is_empty()).map(String::from).collect()
}

impl Nippou {
    // ---------------------------------------------------------------- 画面の仕事に渡す物
    /// 「時間を割り振る」のボタンを出すか
    pub(super) fn time_split(&self, lot: bool) -> bool {
        let (key, data) = (if lot { "time_split_lot_enabled" } else { "time_split_shift_enabled" }, self.conf.user.load_all());
        user_settings::terminal_value(key, &data).cloned().or_else(|| distribution::value(&self.conf.dist, key)).is_some_and(|v| on(&v))
    }

    pub(super) fn given(&self, payload: J) -> J {
        let work = held(&self.work).clone();
        let mut given = self.desk.entry_given(&work, &self.rights);
        let aside: Vec<J> = self.desk.written_aside().into_iter().map(|(key, at)| json!({"key": key, "at": at})).collect();
        for (name, v) in [
            ("payload", payload), ("ui", true.into()), ("settings", json!({"grace": GRACE, "warn": super::conf::WARN_MINUTES, "autosave": AUTOSAVE})), ("buttons", json!({"shift": self.time_split(false), "lot": self.time_split(true)})),
            ("told", json!(*held(&self.told))), ("aside", json!(aside)), ("seen", self.desk.others_told()), ("overdue", self.desk.overdue_path().into()), ("line_note", terminal_line_note(&self.conf, &self.rights).into()),
        ] {
            given[name] = v;
        }
        given
    }

    /// 画面の仕事を1つ頼み、変わった状態(固定した直・呼出)を覚える
    pub(super) fn screen(&self, store: &Store, act: &str, payload: J, more: &[(&str, J)]) -> Done<J> {
        let mut given = self.given(payload);
        more.iter().for_each(|(name, v)| given[*name] = v.clone());
        let told = Screen::new(store, &given, self.now())?.run(act)?;
        {
            let (mut work, changed) = (held(&self.work), &told["ctx"]);
            if let Some(anchor) = changed.get("anchor") {
                work.anchor = Anchor::read(anchor);
            }
            if changed.get("recall").is_some() {
                work.recall = Recall::default();
            }
            if truthy(&changed["return_line"]) {
                work.return_to_terminal();
            }
            if let Some(key) = changed.get("told") {
                let t = |i: usize| key[i].as_str().unwrap_or("").to_string();
                held(&self.told).insert((t(0), t(1), t(2)));
            }
        }
        Ok(told)
    }
    fn asked(&self, req: &Req, act: &str) -> Out {
        Ok(told_answer(&self.screen(req.store()?, act, J::Object(req.body()), &[])?))
    }
    /// 済んだあとの画面の中身
    fn screen_after(&self, req: &Req, state: &J, key: &J, message: &str, problem: &J) -> Done<J> {
        self.screen_with(req, state, key, message, problem, &J::Null)
    }
    /// `gate` は、保存の前に確かめた「前の直」
    fn screen_with(&self, req: &Req, state: &J, key: &J, message: &str, problem: &J, gate: &J) -> Done<J> {
        let after = json!({"state": state, "key": key, "message": message, "problem": problem});
        Ok(self.screen(req.store()?, "view", json!({}), &[("after", after), ("gate", gate.clone())])?["body"].take())
    }

    fn refresh_quietly(&self, key: &Key) {
        if let Err(e) = self.desk.refresh_shift(key) {
            log::error(ENTRY, &format!("集計の作り直しに失敗しました key={}\n{e}", slashed(key)));
        }
    }
    /// 係数を数え直し、画面の合計欄にも入れる
    fn factors_into(&self, state: &mut J, key: &Key) -> J {
        let told = match self.desk.recalculate(key) {
            Ok(told) => told,
            Err(e) => {
                log::error(ENTRY, &format!("負荷係数の計算に失敗しました key={}\n{e}", slashed(key)));
                return J::Null;
            }
        };
        let Some(shown) = factor::shown(&told) else { return J::Null };
        state["header"]["lot_count"] = shown["lot_count"].clone();
        if told["counts"] == true {
            state["header"]["coefficient_lot_count"] = shown["coefficient"].clone();
        }
        shown
    }
    /// 保存した日の集計CSV
    fn export_day(&self, date: &str, line: &str) -> J {
        let refused = self.desk.refusal(line);
        if !refused.is_empty() {
            log::info(ENTRY, &format!("集計CSVを書きませんでした(ほかのライン) key={date}/{line}"));
            let more = if held(&self.work).recall.active { "。共有へは「直した直を共有へ送る」で送ってください" } else { "" };
            return json!({"ok": false, "skipped": true, "dir": "", "message": format!("{refused}{more}")});
        }
        match self.desk.write_day(date, line) {
            Err(e) => {
                log::error(ENTRY, &format!("集計CSVの自動書き出しに失敗しました key={date}/{line}\n{e}"));
                json!({"ok": false, "dir": self.conf.report_dir().display().to_string(), "message": format!("集計CSVは出せませんでした(1分ごとに書き直します): {e}")})
            }
            Ok(got) => {
                let folder = super::text(&got, "folder");
                let mut message = format!("集計CSVを {folder} に出しました");
                let placed = super::paths(&got["placed"]);
                if !placed.is_empty() {
                    let all: Vec<String> = placed.iter().map(|p| p.display().to_string()).collect();
                    log::info(ENTRY, &format!("年月のフォルダに置きました: {}", all.join(", ")));
                    let names: Vec<String> = placed.iter().map(|p| crate::pyos::file_name(p)).collect();
                    message += &format!("(年月のフォルダに {} を置きました)", names.join("・"));
                }
                let counts: Map<String, J> = got["files"].as_object().into_iter().flatten().map(|(kind, v)| (kind.clone(), v[1].clone())).collect();
                json!({"ok": true, "dir": folder, "counts": counts, "legend_reissued": !placed.is_empty(), "message": message})
            }
        }
    }

    // ---------------------------------------------------------------- 日報入力
    fn entry_page(&self, req: &Req) -> Out {
        let (loaded, store, now) = (self.desk.now().awake, req.store()?, self.current(req)?);
        self.desk.look_around(&now.key);
        let view = self.screen(store, "open", json!({}), &[])?["body"].take();
        let line = now.key.1;
        let choices = self.desk.masters.stops(&self.conf, &self.copier, false).choices();
        let codes: Vec<(String, J)> = choices.as_array().into_iter().flatten().flat_map(|g| g["reasons"].as_array().into_iter().flatten()).map(|r| (py_str(&r["code"]), r["text"].clone())).collect();
        let text_of = |code: &J| codes.iter().rev().find(|(c, _)| code == c.as_str()).map_or(J::Null, |(_, t)| t.clone());
        let frequent: Vec<J> = if codes.is_empty() { vec![] } else {
            let texts: BTreeSet<&String> = codes.iter().map(|(c, _)| c).collect();
            let told = self.screen(store, "frequent", json!({}), &[("texts", json!(texts))])?;
            told["go"].as_array().into_iter().flatten().map(|code| json!({"code": code, "text": text_of(code)})).collect()
        };
        let (out, second) = (self.conf.report_dir(), self.conf.report_dir2());
        let set = self.conf.user.load_all().get("report_output_dir").and_then(J::as_str).is_some_and(|t| !strip(t).is_empty());
        let out_dir = json!({"path": out.display().to_string(), "is_default": !set, "second": second.filter(|d| *d != out).map_or_else(String::new, |d| d.display().to_string()), "settings_url": "/settings?tab=paths"});
        let t = &*TEXTS;
        let more = json!({
            "columns": t["columns"], "column_groups": t["column_groups"], "top_fields": t["top_fields"], "total_fields": t["total_fields"].get(&line).unwrap_or(&t["total_fields"][""]),
            "lot_count_auto": factor::applies(&line), "coefficient_auto": factor::counts(&line), "reason_field": t["reason_field"], "stop_pairs": t["stop_pairs"], "stop_slot_of": t["stop_slot_of"], "stop_marks": t["stop_marks"],
            "stop_seed": t["stop_seed"], "row_count": t["row_count"], "stop_choices": choices, "stop_codes": codes.iter().map(|c| &c.0).collect::<Vec<_>>(), "frequent_stops": frequent, "shift_end": view["shift_end"], "marks": t["marks"],
            "stop_code_families": t["stop_code_families"], "extra_families": t["extra_families"], "interleaf_choices": t["interleaf_choices"], "view": view, "out_dir": out_dir, "maru_sub": held(&self.work).maru_sub.clone(),
            "time_split_shift": self.time_split(false), "time_split_lot": self.time_split(true), "tab_loaded_at": format!("{loaded:.3}")});
        self.page(req, "entry.html", "entry", view["ribbon"].clone(), more)
    }

    fn shift_key(&self, req: &Req) -> Out {
        self.desk.look_around(&self.current(req)?.key);
        let mut asked = Map::new();
        for (k, v) in &req.ask.query {
            asked.entry(k.clone()).or_insert_with(|| v.as_str().into());
        }
        Ok(told_answer(&self.screen(req.store()?, "key", J::Object(asked), &[])?))
    }

    fn entry_lot(&self, req: &Req) -> Out {
        let (c, shown) = (&self.conf, |all: Vec<std::path::PathBuf>| all.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
        let places = json!({"copies": c.local.join("cache").join("source").display().to_string(), "wait": WAIT, "lots": shown(c.lot_paths()), "allocations": shown(c.hiki_paths()), "orders": shown(c.order_paths()), "table": "仕掛",
            "material": c.material().display().to_string(), "note_table": "注意_包装仕様", "coils": shown(c.coil_paths())});
        Ok(told_answer(&self.screen(req.store()?, "lot", J::Object(req.body()), &[("gw", places)])?))
    }

    fn entry_save(&self, req: &Req) -> Out {
        let payload = J::Object(req.body());
        let draft = truthy(&payload["draft"]);
        let silent = truthy(&payload["silent"]) || draft;
        let mut told = self.screen(req.store()?, "save", payload, &[])?;
        let Some(go) = told.get_mut("go").map(J::take) else { return Ok(told_answer(&told)) };
        let (mut state, asked, problem) = (go["state"].clone(), &go["key"], &go["problem"]);
        let (key, now) = (page_key(asked).ok_or("書き先がありません")?, self.now());
        let shift = shift_of(&key);
        self.desk.look_around(&shift);
        let kept = match self.desk.save_grid(&shift, key.3, &Grid::given(&state), None, true) {
            Ok(kept) => kept,
            Err(e) => {
                log::error(ENTRY, &format!("保存に失敗しました key={}\n{e}", named(&key)));
                let mut body = self.screen_with(req, &state, asked, "", problem, &go["gate"])?;
                (body["message"], body["saved"]) = (format!("保存に失敗しました: {e}").into(), false.into());
                return Ok(say(500, &body));
            }
        };
        let test = truthy(&kept["test"]);
        if silent && !draft {
            held(&self.work).last_autosave = Some(now);
        }
        self.desk.note_editing(&key);
        let counted = self.factors_into(&mut state, &shift);
        self.refresh_quietly(&shift);
        let past = {
            let (work, current) = (held(&self.work), (&go["current"][0], &go["current"][1]));
            let r = &work.recall;
            r.active && (&r.date, &r.line, &r.shift) == (&shift.0, &shift.1, &shift.2) && !(*current.0 == shift.0.as_str() && *current.1 == shift.2.as_str() && work.terminal_line == shift.1)
        };
        let exported = if (!silent || past) && !test { self.export_day(&shift.0, &shift.1) } else { J::Null };
        if self.desk.refusal(&shift.1).is_empty() && !test {
            let after = || -> Done<()> {
                let next = self.desk.recalculate_following(&shift)?;
                if !next.is_empty() {
                    self.desk.settle(&next, false)?.iter().for_each(|note| log::info(ENTRY, &format!("あとの直: {note}")));
                }
                Ok(())
            };
            if let Err(e) = after() {
                log::error(ENTRY, &format!("あとの直の係数を数え直せませんでした key={}\n{e}", slashed(&shift)));
            }
        }
        log::info(ENTRY, &format!("save ok silent={} key={}", py_str(&silent.into()), named(&key)));
        let mut body = self.screen_with(req, &state, asked, if silent { "" } else { "保存しました" }, problem, &go["gate"])?;
        for (name, v) in [("saved", true.into()), ("saved_at", now.format("%H:%M:%S").to_string().into()), ("load_factor", counted), ("export", exported)] {
            body[name] = v;
        }
        if !silent {
            body["sound_cue"] = "saved".into();
        }
        Ok(say(200, &body))
    }

    fn entry_new_page(&self, req: &Req) -> Out {
        let store = req.store()?;
        let mut told = self.screen(store, "newpage", J::Object(req.body()), &[])?;
        let Some(go) = told.get_mut("go").map(J::take) else { return Ok(told_answer(&told)) };
        let (mut state, key) = (go["state"].clone(), page_key(&go["key"]).ok_or("書き先がありません")?);
        let (shift, grid) = (shift_of(&key), Grid::given(&state));
        let make = || -> Done<(i64, bool)> {
            let kept = self.desk.save_grid(&shift, key.3, &grid, None, true)?;
            let next = store.page_numbers(&shift)?.into_iter().max().unwrap_or(0) + 1;
            let mut empty = Grid::empty();
            empty.header.insert("worker".into(), grid.head("worker").into());
            empty.day_shift = grid.day_shift;
            self.desk.save_grid(&shift, next, &empty, None, true)?;
            Ok((next, truthy(&kept["test"])))
        };
        let (next, test) = match make() {
            Ok(done) => done,
            Err(e) => {
                log::error(ENTRY, &format!("新しいページを作れませんでした key={}\n{e}", named(&key)));
                return Ok(refuse(500, "save_failed", &format!("新しいページを作れませんでした: {e}")));
            }
        };
        self.factors_into(&mut state, &shift);
        self.refresh_quietly(&shift);
        if !test {
            self.export_day(&shift.0, &shift.1);
        }
        button("new_page", &shift.1, &next.to_string());
        log::info(ENTRY, &format!("new page key={} -> ページ{next}", named(&key)));
        Ok(say(200, &json!({"page": next, "message": format!("第{}ページを保存し、第{next}ページを出しました", key.3)})))
    }

    fn entry_distribute(&self, req: &Req, lot: bool) -> Out {
        let mut told = self.screen(req.store()?, if lot { "distribute-lot" } else { "distribute-times" }, J::Object(req.body()), &[])?;
        let Some(go) = told.get_mut("go").map(J::take) else { return Ok(told_answer(&told)) };
        let t = |i: usize| go["key"][i].as_str().unwrap_or("").to_string();
        let key = (t(0), t(1), t(2));
        for part in go["save"].as_array().into_iter().flatten() {
            if let Err(e) = self.desk.save_grid(&key, part["page"].as_i64().unwrap_or(1), &Grid::given(&part["state"]), None, false) {
                log::error(ENTRY, &format!("時間の割り振りの保存に失敗しました\n{e}"));
                return Ok(refuse(500, "save_failed", &format!("ほかのページを保存できませんでした: {e}")));
            }
        }
        self.refresh_quietly(&key);
        button(if lot { "distribute_lot" } else { "distribute_times" }, &key.1, super::text(&go, "extra"));
        let mut body = self.screen_after(req, &go["state"], &go["screen_key"], "", &go["problem"])?;
        (body["distributed"], body["message"]) = (go["summary"].clone(), go["message"].clone());
        Ok(say(200, &body))
    }

    fn entry_handover(&self, req: &Req) -> Out {
        let mut told = self.screen(req.store()?, "handover", J::Object(req.body()), &[])?;
        let Some(go) = told.get_mut("go").map(J::take) else { return Ok(told_answer(&told)) };
        let (worker, editor) = (super::text(&go, "worker"), held(&self.work).editor(&self.rights));
        let key = self.current(req)?.key;
        let after = self.desk.take_over(&key, worker, editor)?;
        button("handover_take", &key.1, &format!("{worker} ← {}直", go["count"]));
        Ok(say(200, &json!({"message": format!("前の直を引き継ぎました。入力を始められます。\n{}", after.notes().join("\n")), "handover": after.json(), "next": "/"})))
    }

    fn entry_close(&self, _: &Req) -> Out {
        let work = held(&self.work).clone();
        let done = self.desk.close(&work, &self.rights, &button)?;
        if done.queued {
            self.desk.queued.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(say(200, &done.body))
    }

    fn entry_line(&self, req: &Req) -> Out {
        let body = J::Object(req.body());
        let (line, sub) = (said(&body, "line"), said(&body, "maru_sub"));
        if !LINE_NAMES.contains(&line.as_str()) {
            return Ok(refuse(400, "bad_line", "そのラインはありません"));
        }
        let problem = {
            let mut work = held(&self.work);
            if !work.admin {
                return Ok(refuse(403, "not_admin", "ラインを変えるには管理者モードが要ります(設定・管理者の「この端末のライン」)"));
            }
            work.set_terminal_line(&self.conf, &line, &sub).err()
        };
        button("line_select", &line, "");
        let (key, store, label) = (self.current(req)?.key, req.store()?, line_names::label(&line, ""));
        let page = {
            let r = &held(&self.work).recall;
            if r.active { r.page } else { store.page_numbers(&key)?.into_iter().max().unwrap_or(0).max(1) }
        };
        let message = match &problem {
            None => format!("{label} に切り替えました(この端末に覚えました。起動し直しても変わりません)"),
            Some(why) => format!("{label} に切り替えましたが、この端末に覚えられませんでした ── 起動し直すと元に戻ります。設定ファイルに書けるか確かめてください{}", if why.is_empty() { String::new() } else { format!("({why})") }),
        };
        let found = store.entry_page(&(key.0, line, key.2, page))?;
        let state = super::entry::screen::grid_json(&found.map_or_else(Grid::empty, |p| Grid::from_page(&p)));
        let mut view = self.screen_after(req, &state, &J::Null, &message, &J::Null)?;
        (view["maru_sub"], view["remembered"]) = (held(&self.work).maru_sub.clone().into(), problem.is_none().into());
        Ok(say(200, &view))
    }

    // ---------------------------------------------------------------- 作業者・停止理由
    fn staff_members(&self, _: &Req) -> Out {
        let (mut found, _) = self.desk.masters.staff(&self.conf, &self.copier);
        found.sort_by(|a, b| a.reading.cmp(&b.reading));
        let teams: Vec<J> = TEAMS.iter().map(|team| json!({"team": team, "names": found.iter().filter(|m| m.team == *team).map(|m| &m.name).collect::<Vec<_>>()})).collect();
        Ok(say(200, &json!({"teams": teams, "total": found.len(), "message": if found.is_empty() { "班員名簿を取得できませんでした。名前は直接入力できます。" } else { "" }})))
    }

    fn staff_preselect(&self, req: &Req) -> Out {
        let body = J::Object(req.body());
        let (roster, mut picked) = (names(body.get("roster")), Vec::<String>::new());
        for name in split_worker(&said(&body, "current")) {
            if roster.contains(&name) && !picked.contains(&name) {
                picked.push(name);
            }
        }
        Ok(say(200, &json!({"checked": picked})))
    }

    fn staff_apply(&self, req: &Req) -> Out {
        let body = J::Object(req.body());
        let (checked, roster, suffix) = (names(body.get("names")), names(body.get("roster")), said(&body, "trainee_suffix"));
        if checked.is_empty() {
            return Ok(refuse(422, "empty", "作業者を選んでください"));
        }
        let kept = split_worker(&said(&body, "current")).into_iter().filter(|n| !roster.contains(n)).collect::<Vec<_>>().join(" ");
        let picked = checked.iter().map(|n| format!("{n}{suffix}")).collect::<Vec<_>>().join(" ");
        let text = [kept, picked].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        button("staff_names_output", "", &text);
        Ok(say(200, &json!({"worker": text, "message": format!("{}名を反映しました", checked.len())})))
    }

    fn stop_reasons(&self, _: &Req) -> Out {
        let found = self.desk.masters.stops(&self.conf, &self.copier, false);
        let shown = |code: &str, label: &str| if label.is_empty() && !code.is_empty() { format!("{code}(名前なし)") } else { label.to_string() };
        let categories: Vec<J> = super::masters::Stops::NAMES.iter().zip(&found.reasons).map(|(name, rows)| {
            json!({"category": name, "reasons": rows.iter().map(|r| json!({"label": r.label, "code": r.code, "shown": shown(&r.code, &r.label)})).collect::<Vec<_>>()})
        }).collect();
        let none = found.reasons.iter().all(|rows| rows.is_empty());
        Ok(say(200, &json!({"categories": categories, "message": if none { "停止理由を取得できませんでした。停止内訳.csv か伝送用ファイルを確認してください。" } else { "" }})))
    }

    fn all_stop(&self, req: &Req) -> Out {
        let body = J::Object(req.body());
        let labels: Vec<J> = self.desk.masters.stops(&self.conf, &self.copier, false).reasons.iter().flatten().map(|r| json!([r.label, r.code])).collect();
        let reason = strip(&said(&body, "reason")).to_string();
        let mut told = self.screen(req.store()?, "all-stop", body, &[("labels", labels.into())])?;
        let Some(go) = told.get_mut("go").map(J::take) else { return Ok(told_answer(&told)) };
        let key = page_key(&go["key"]).ok_or("書き先がありません")?;
        let shift = shift_of(&key);
        if let Err(e) = self.desk.save_grid(&shift, key.3, &Grid::given(&go["state"]), None, false) {
            log::error(STAFF, &format!("全停入力の保存に失敗しました\n{e}"));
            return Ok(refuse(500, "save_failed", &format!("保存に失敗しました: {e}")));
        }
        let settled = self.desk.settle(std::slice::from_ref(&shift), true)?;
        log::info(STAFF, &format!("all stop executed shift={} line={} reason={reason} page={}", shift.2, shift.1, key.3));
        Ok(say(200, &json!({"message": format!("全停入力しました(第{}ページ)", key.3), "page": key.3, "settled": settled, "next": "/"})))
    }
}
