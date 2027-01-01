//! 日報の小さな道: タブ・音・ログ。元: `app/routes/tab.py` `sound.py` `logs.py`

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, TimeDelta};
use serde_json::{json, Map, Value as J};

use super::conf::{playable, sound_files, sound_named, AUTO_MINUTES, WARN_MINUTES};
use super::doors::{number_of, refuse, say, Out, Req, Way, TAB};
use super::front::{held, Nippou};
use super::sounds::{known_suffix, spec, Spec, SOUNDS, SUFFIXES};
use crate::event_log::{self as rule, clip, Record, SCOPES, STATUSES, WHY_COUNT};
use crate::http::Answer;
use crate::log::{self, Level};
use crate::pyjson::py_str;
use crate::pyjson::truthy;
use crate::pynum::strip;
use crate::pystr::head;

const SOUND: &str = "nippou.app.routes.sound";
const LOGS: &str = "nippou.routes.logs";
const DEFAULT_DAYS: i64 = 7;
const MAX_DAYS: i64 = 93;
const CLIENT_PER_MINUTE: usize = 30;

pub(super) const WAYS: &[Way] = &[
    ("POST", "/api/tab/claim", |me, req| me.tab_named(req, |me, req, tab| {
        let v = held(&me.tabs).claim(tab, me.desk.now().awake, hidden(req), number_of(req.body().get("loaded")));
        if !v.may_edit {
            log::info(TAB, &format!("2枚目のタブが開きました(見るだけ): others={}", v.others));
        }
        v.json()
    })),
    ("POST", "/api/tab/ping", |me, req| me.tab_named(req, |me, req, tab| held(&me.tabs).ping(tab, me.desk.now().awake, hidden(req)).json())),
    ("POST", "/api/tab/take", |me, req| me.tab_named(req, |me, _, tab| {
        log::info(TAB, "入力するタブが移りました");
        held(&me.tabs).take(tab, me.desk.now().awake).json()
    })),
    ("POST", "/api/tab/hide", |me, req| {
        let tab = beacon(req);
        if !tab.is_empty() {
            held(&me.tabs).hide(&tab, me.desk.now().awake);
        }
        Ok(say(200, &json!({"ok": true})))
    }),
    ("POST", "/api/tab/release", |me, req| {
        let tab = beacon(req);
        if !tab.is_empty() && !held(&me.tabs).release(&tab, me.desk.now().awake, number_of(req.body().get("loaded"))) {
            log::info(TAB, "閉じる合図より先に、同じタブの新しい画面が名乗っていました(外しません)");
        }
        Ok(say(200, &json!({"ok": true})))
    }),
    ("GET", "/api/sound/state", Nippou::sound_state),
    ("GET", "/api/sound/cues", |me, _| Ok(say(200, &json!({"cues": playable(&me.conf)})))),
    ("GET", "/api/sound/due", Nippou::sound_due),
    ("GET", "/sound/<key>", Nippou::sound_play),
    ("GET", "/sound/preview", |me, req| match sound_named(&me.conf, req.arg("name")) {
        Some(path) => send(&path),
        None => Ok(refuse(404, "no_file", "その音声ファイルはありません")),
    }),
    ("GET", "/api/log/events", Nippou::log_events),
    ("GET", "/api/log/event/<id>", Nippou::log_event),
    ("POST", "/api/log/event/<id>/analysis", Nippou::log_analysis),
    ("POST", "/api/log/csv", Nippou::log_csv),
    ("POST", "/api/log/client", Nippou::log_client),
];

/// 1分あたりの数を数える
#[derive(Default)]
pub(super) struct Flood(Mutex<Option<(Instant, usize)>>);

impl Flood {
    fn over(&self) -> bool {
        let mut seen = held(&self.0);
        let (from, n) = seen.filter(|(from, _)| from.elapsed() <= Duration::from_secs(60)).unwrap_or((Instant::now(), 0));
        *seen = Some((from, n + 1));
        n + 1 > CLIENT_PER_MINUTE
    }
}

fn hidden(req: &Req) -> bool {
    req.body().get("hidden").is_some_and(truthy)
}
/// 閉じる合図は、見出しを付けられないことがある
fn beacon(req: &Req) -> String {
    Some(req.tab()).filter(|t| !t.is_empty()).unwrap_or_else(|| head(strip(&req.body().get("tab").map_or_else(String::new, py_str)), 80).into())
}
fn send(path: &Path) -> Out {
    let suffix = path.extension().map_or_else(String::new, |e| e.to_string_lossy().to_lowercase());
    let mime = match suffix.as_str() {
        "wav" => "audio/x-wav",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        _ => "application/octet-stream",
    };
    Ok(Answer::new(200, mime, std::fs::read(path).map_err(|e| crate::pyos::open_text(&e, path))?))
}
fn day(text: &str) -> Option<NaiveDate> {
    crate::pytime::iso_date(text)
}
/// 絞り込み(範囲・端末・語)
fn filters(get: impl Fn(&str) -> Option<J>) -> (String, String, String) {
    let text = |k: &str| get(k).filter(truthy).map_or_else(String::new, |v| py_str(&v));
    let scope = get("scope").map_or_else(String::new, |v| py_str(&v));
    (if SCOPES.iter().any(|s| s.0 == scope) { scope } else { SCOPES[0].0.into() }, text("terminal"), text("q"))
}

impl Nippou {
    fn tab_named(&self, req: &Req, work: fn(&Nippou, &Req, &str) -> J) -> Out {
        let tab = req.tab();
        Ok(if tab.is_empty() { refuse(400, "no_tab", "タブを見分けられませんでした") } else { say(200, &work(self, req, &tab)) })
    }

    // ---------------------------------------------------------------- 音
    fn sound_of(&self, s: &Spec) -> J {
        let (file, path, (label, when)) = (self.conf.sound_file(s.key), self.conf.sound_path(s.key), s.texts(WARN_MINUTES, AUTO_MINUTES));
        let found = path.as_ref().and_then(|p| p.metadata().ok()).filter(|m| m.is_file());
        let error = match &path {
            None => "鳴らしません".into(),
            Some(_) if found.is_none() => "ファイルがありません(音は鳴らず、画面の文言だけになります)".into(),
            Some(p) if !known_suffix(&p.to_string_lossy()) => {
                let mut all = SUFFIXES;
                all.sort_unstable();
                format!("この拡張子は配れません: {}", all.join(" / "))
            }
            _ => String::new(),
        };
        json!({"key": s.key, "label": label, "message": s.message, "when": when, "default_file": s.default_file, "file": file, "off": file.is_empty(), "path": path.as_ref().map_or_else(String::new, |p| p.display().to_string()),
            "exists": found.is_some(), "size": found.map_or(0, |m| m.len()), "playable": error.is_empty(), "error": error})
    }
    fn sound_state(&self, _: &Req) -> Out {
        let (files, problem) = sound_files(&self.conf);
        Ok(say(200, &json!({"sounds": SOUNDS.iter().map(|s| self.sound_of(s)).collect::<Vec<_>>(), "dir": self.conf.sound_dir().display().to_string(), "files": files, "dir_error": problem})))
    }
    fn sound_play(&self, req: &Req) -> Out {
        let Some(s) = spec(req.part(0)) else { return Ok(refuse(404, "not_found", "その音はありません")) };
        match self.conf.sound_path(s.key).filter(|p| p.is_file()) {
            None => Ok(refuse(404, "no_file", "音声ファイルがありません")),
            Some(p) if !known_suffix(&p.to_string_lossy()) => Ok(refuse(415, "bad_type", "この拡張子は配れません")),
            Some(p) => send(&p),
        }
    }

    /// いまが出番の音
    fn sound_due(&self, req: &Req) -> Out {
        let (on, store) = (playable(&self.conf), req.store()?);
        let clock = self.current(req)?.clock;
        let (line, force, recall) = {
            let work = held(&self.work);
            (work.line.clone(), work.day_shift(), work.recall.active)
        };
        let (day, shift) = (clock.today(req.now, force), clock.now(req.now, force));
        let date = super::entry::clock::date_text(day);
        let mut found = vec![];
        if self.shifts.changed((date.clone(), shift.clone())) && !recall {
            found.push(("shift_started", format!("{date} {shift} が始まりました")));
        }
        if !recall && !store.closed(&day.to_string(), &line, &shift)? && clock.bounds(&shift).is_some() {
            let left = clock.minutes_left(req.now, force);
            if (0..=WARN_MINUTES).contains(&left) {
                let when = if left == 0 { "終了時刻超過".to_string() } else { format!("終了{left}分前") };
                found.insert(0, ("print_reminder", format!("【{shift} {when}】日報の入力をお確かめください！")));
            }
        }
        for (key, note) in found {
            let sound = on.contains(&key);
            if !(sound || spec(key).is_some_and(|s| s.tell_without_sound)) || !self.cues.take(&format!("{key}:{date}:{shift}")) {
                continue;
            }
            log::info(SOUND, &format!("音の出番です: {key} ({note})"));
            return Ok(say(200, &json!({"cues": on, "play": {"key": key, "message": note, "url": format!("/sound/{key}"), "sound": sound}})));
        }
        Ok(say(200, &json!({"cues": on, "play": null})))
    }

    // ---------------------------------------------------------------- ログ
    fn log_events(&self, req: &Req) -> Out {
        let (today, back) = (req.now.date(), TimeDelta::days(DEFAULT_DAYS - 1));
        let end = day(req.arg("end")).unwrap_or(today);
        let (start, end) = match day(req.arg("start")).unwrap_or(end - back) {
            start if start > end => (end, start),
            start => (start, end),
        };
        let start = if (end - start).num_days() >= MAX_DAYS { end - TimeDelta::days(MAX_DAYS - 1) } else { start };
        let (scope, terminal, text) = filters(|k| req.ask.arg(k).map(J::from));
        let store = self.diary.events();
        let (records, notes) = (store.load(start, end), store.analyses());
        let rows: Vec<J> = rule::select(&records, &scope, &terminal, &text, 500).into_iter().map(|r| rule::list_row(r, notes.get(&r.get("id").map_or_else(String::new, py_str)))).collect();
        let counts: Map<String, J> = SCOPES.iter().map(|(key, _, kinds)| (key.to_string(), records.iter().filter(|r| r.get("kind").and_then(J::as_str).is_some_and(|k| kinds.contains(&k))).count().into())).collect();
        Ok(say(200, &json!({"rows": rows, "start": start.to_string(), "end": end.to_string(), "filters": {"scope": scope, "terminal": terminal, "text": text}, "counts": counts, "terminals": rule::terminals(&records),
            "status": self.diary.status(), "scopes": SCOPES.iter().map(|(key, label, _)| json!({"key": key, "label": label})).collect::<Vec<_>>()})))
    }

    fn log_event(&self, req: &Req) -> Out {
        let (store, id) = (self.diary.events(), req.part(0));
        let (Some(target), records) = store.find(id, req.now.date()) else {
            return Ok(refuse(404, "not_found", &format!("番号 {id} の記録が見つかりません(番号の打ち間違いか、置き場所を変える前の記録です)")));
        };
        let sheet = rule::sheet(&target, &rule::timeline(&records, &target), store.analyses().get(id));
        Ok(say(200, &json!({"sheet": sheet, "why_count": WHY_COUNT, "statuses": STATUSES.iter().map(|(key, label)| json!({"key": key, "label": label})).collect::<Vec<_>>()})))
    }

    fn log_analysis(&self, req: &Req) -> Out {
        let (store, id) = (self.diary.events(), req.part(0));
        let (Some(target), records) = store.find(id, req.now.date()) else { return Ok(refuse(404, "not_found", &format!("番号 {id} の記録が見つかりません"))) };
        let note = store.save_analysis(id, &req.body(), req.now).map_err(|e| e.to_string())?;
        let status = note.get("status").and_then(J::as_str).unwrap_or("");
        log::info(LOGS, &format!("なぜなぜを残しました: {id} ({})", STATUSES.iter().find(|s| s.0 == status).map_or("", |s| s.1)));
        Ok(say(200, &json!({"sheet": rule::sheet(&target, &rule::timeline(&records, &target), Some(&note)), "message": format!("{id} のなぜなぜを残しました")})))
    }

    fn log_csv(&self, req: &Req) -> Out {
        let (body, today) = (req.body(), req.now.date());
        let at = |k: &str| body.get(k).map(py_str).and_then(|t| day(&t));
        let (start, end) = match (at("start"), at("end")) {
            (Some(s), Some(e)) => (s.min(e), s.max(e)),
            _ => (today - TimeDelta::days(DEFAULT_DAYS - 1), today),
        };
        let (store, (scope, terminal, text)) = (self.diary.events(), filters(|k| body.get(k).cloned()));
        let records = store.load(start, end);
        let picked = rule::select(&records, &scope, &terminal, &text, 100_000);
        if picked.is_empty() {
            return Ok(refuse(400, "empty", "この絞り込みでは1件もありません"));
        }
        Ok(match store.export_csv(&picked, &store.analyses(), req.now) {
            Ok(path) => say(200, &json!({"path": path.display().to_string(), "message": format!("{}件をCSVに出しました: {}", picked.len(), path.display())})),
            Err(e) => refuse(500, "write_failed", &format!("CSVを書けませんでした: {}", crate::pyos::open_text(&e, Path::new(&self.diary.folder())))),
        })
    }

    /// 画面(JS)で起きたエラー
    fn log_client(&self, req: &Req) -> Out {
        if self.doors.flood.over() {
            return Ok(say(200, &json!({"id": "", "skipped": true})));
        }
        let body = req.body();
        let text = |k: &str| body.get(k).filter(|v| truthy(v)).map_or_else(String::new, py_str);
        let mut asked: Record = req.asked().clone();
        asked.remove("action");
        let screen = Some(text("screen")).filter(|s| !s.is_empty()).unwrap_or_else(|| asked.get("screen").map_or_else(String::new, py_str));
        let message = clip(&text("message"), 500);
        let crumbs: Vec<String> = body.get("crumbs").and_then(J::as_array).map_or_else(Vec::new, |c| c[c.len().saturating_sub(20)..].iter().map(|c| clip(&py_str(c), 120)).collect());
        let id = self.diary.record("client", "", req.now, json!({
            "screen": screen, "label": "画面のエラー", "message": message, "where": clip(&text("where"), 200), "cause": clip(Some(text("kind")).filter(|k| !k.is_empty()).as_deref().unwrap_or("error"), 40),
            "trace": clip(&text("stack"), 8000), "crumbs": crumbs, "version": text("version")}), &asked);
        self.diary.plain(LOGS, Level::Warning, &format!("[{id}] 画面のエラー: {message} ({screen})"));
        Ok(say(200, &json!({"id": id})))
    }
}

