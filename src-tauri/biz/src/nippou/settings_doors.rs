//! 設定の画面と、場所・配布設定・パスワード・目標・停止内訳の道。元: `app/routes/settings.py`

use std::path::{Path, PathBuf};

use nippou_core::stops::{parse_csv, Reason};
use serde_json::{json, Map, Value as J};

use super::calc_doors::{unread_text, FORMATS};
use super::conf::{AUTO_MINUTES, PATH_KEYS, WARN_MINUTES};
use super::doors::{refuse, say, Out, Req, Way};
use super::entry::{around, checks, split};
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::master_doors::word;
use super::masters::{goal_text, loose_text, Targets};
use super::settings_view::{csv_problems, field_label, fields, NAME as VIEW};
use super::shift::BASE;
use super::sounds::{self, SOUND_OFF};
use super::storage::{browse, each, TEXTS};
use super::store::Done;
use super::text;
use crate::admin_password::{self, FIRST};
use crate::connection::file_state;
use crate::distribution::{self, Refused, Terminal};
use crate::http::{Answer, Part};
use crate::line_names::{DEFINITIONS, LINE_NAMES};
use crate::log;
use crate::log_names;
use crate::native::kit::version_problem;
use crate::pynum::strip;
use crate::pyos::{self, make_dirs, open_text, os_text};
use crate::pypath::{parent_text, path_text};
use crate::user_settings;

const NAME: &str = "nippou.app.routes.settings";
const DIST: &str = "nippou.distribution";
const TARGETS: &str = "nippou.services.targets";
const BOM: &str = "\u{feff}";
/// (設定の鍵が要るか, 名前)
pub(super) const SPLITS: [(bool, &str, &str); 2] = [(false, "shift", "時間を割り振る"), (true, "lot", "LOTで時間を割り振る")];

pub(super) const WAYS: &[Way] = &[
    ("GET", "/settings", Nippou::settings_page),
    ("GET", "/api/settings/state", |me, req| Ok(say(200, &me.settings_state(req.now)))),
    ("POST", "/api/settings/paths", Nippou::save_paths),
    ("POST", "/api/settings/paths/recheck", Nippou::recheck),
    ("POST", "/api/settings/access-rights", Nippou::read_again),
    ("POST", "/api/settings/sync-shift", Nippou::sync_shift),
    ("POST", "/api/settings/admin-password", Nippou::change_word),
    ("POST", "/api/settings/distribution/export", Nippou::dist_export),
    ("POST", "/api/settings/distribution/reapply", |me, req| {
        button("distribution_reapply", "", "");
        let asked = me.dist_key(req, "配布設定を読み込み直す").and_then(|()| distribution::reapply(&me.conf.dist, &me.conf.user, &req.now.format("%Y-%m-%d %H:%M").to_string()));
        me.dist_reply(req, asked)
    }),
    ("POST", "/api/settings/distribution/remove", |me, req| {
        button("distribution_remove", "", "");
        let asked = me.dist_key(req, "配布設定を消す").and_then(|()| distribution::remove(&me.conf.dist));
        me.dist_reply(req, asked)
    }),
    ("GET", "/api/fs/list", |me, req| Ok(say(200, &browse(&me.conf, req.arg("path"))))),
    ("POST", "/api/settings/line-targets/template", Nippou::target_template),
    ("POST", "/api/settings/line-targets/reload", Nippou::target_reload),
    ("POST", "/api/settings/line-targets/upload", Nippou::target_upload),
    ("POST", "/api/settings/line-targets/import", Nippou::target_import),
    ("POST", "/api/settings/stop-reasons/template", Nippou::stop_template),
    ("POST", "/api/settings/stop-reasons/reload", Nippou::stop_reload),
    ("POST", "/api/settings/stop-reasons/upload", Nippou::stop_upload),
];

fn not_admin(what: &str) -> Answer {
    refuse(403, "not_admin", &format!("{what}は管理者モードでのみ可能です"))
}
/// 拡張子(`.` から)。無ければ空
pub(super) fn suffix(name: &str) -> String {
    name.rfind('.').filter(|i| *i > 0 && i + 1 < name.len()).map_or_else(String::new, |i| name[i..].into())
}
/// 拡張子を替えた名前
fn swapped(path: &Path, to: &str) -> PathBuf {
    let name = pyos::file_name(path);
    let stem = name.len() - suffix(&name).len();
    path.with_file_name(format!("{}{to}", &name[..stem]))
}
/// 置き場所を作って書く。だめなら、そのわけ
fn put(path: &Path, body: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        make_dirs(dir)?;
    }
    std::fs::write(path, body).map_err(|e| open_text(&e, path))
}
fn not_written(what: &str, path: &Path, why: &str) -> Answer {
    log::error(NAME, &format!("{what}を書けませんでした: {}\n{why}", path.display()));
    refuse(500, "write_failed", &format!("書けませんでした: {why}"))
}

/// 送られてきたファイル(名前と中身)。無い・空なら、断りの答え
fn sent_file<'a>(form: &'a [Part<'_>]) -> Result<(&'a str, &'a [u8]), Answer> {
    let Some(file) = form.iter().find(|p| p.name == "file" && !strip(&p.filename).is_empty()) else { return Err(refuse(400, "no_file", "ファイルが選ばれていません")) };
    if file.content.iter().all(|b| b.is_ascii_whitespace() || *b == 0x0b) {
        return Err(refuse(422, "empty", &format!("{} は空でした", file.filename)));
    }
    Ok((&file.filename, file.content))
}
fn agreed(form: &[Part<'_>]) -> bool {
    form.iter().any(|p| p.name == "apply" && p.filename.is_empty() && !p.content.is_empty())
}

// ---------------------------------------------------------------- 停止内訳の CSV
/// 記号・名前・備考
type Line<'a> = (&'a Reason, &'a str);

fn stop_csv(groups: [Vec<Line>; 3]) -> String {
    let cell = |t: &str| if t.contains([',', '"', '\n', '\r']) { format!("\"{}\"", t.replace('"', "\"\"")) } else { t.to_string() };
    let words = |name: &'static str| each(&TEXTS, name).filter_map(J::as_str);
    let mut lines: Vec<String> = words("stop_note").map(|t| format!("# {t}")).collect();
    lines.push(words("stop_header").collect::<Vec<_>>().join(","));
    for (i, rows) in groups.iter().enumerate() {
        lines.extend(rows.iter().map(|(r, note)| format!("{},{},{},{}", i + 1, cell(&r.code), cell(&r.label), cell(note))));
    }
    lines.join("\r\n") + "\r\n"
}

/// 前と後の違い。`(記号, 分類の番号, 名前)` の並びを比べる
fn stop_diff(before: &[&Vec<Reason>; 3], after: &[&Vec<Reason>; 3]) -> J {
    fn flat<'a>(all: &[&'a Vec<Reason>; 3]) -> Vec<(&'a str, usize, &'a str)> {
        let mut out: Vec<(&str, usize, &str)> = Vec::new();
        for (i, rows) in all.iter().enumerate() {
            for r in rows.iter().filter(|r| !r.code.is_empty()) {
                match out.iter_mut().find(|o| o.0 == r.code) {
                    Some(old) => (old.1, old.2) = (i, &r.label),
                    None => out.push((&r.code, i, &r.label)),
                }
            }
        }
        out
    }
    let call = |i: usize| TEXTS["stop_groups"][i]["call"].clone();
    let (old, new) = (flat(before), flat(after));
    let was = |code: &str| old.iter().find(|o| o.0 == code);
    let one = |(code, i, label): &(&str, usize, &str)| json!({"code": code, "label": label, "category": call(*i)});
    json!({
        "added": new.iter().filter(|n| was(n.0).is_none()).map(one).collect::<Vec<_>>(),
        "removed": old.iter().filter(|o| new.iter().all(|n| n.0 != o.0)).map(one).collect::<Vec<_>>(),
        "renamed": new.iter().filter_map(|n| Some((n, was(n.0)?))).filter(|(n, o)| n.2 != o.2).map(|(n, o)| json!({"code": n.0, "before": o.2, "label": n.2, "category": call(n.1)})).collect::<Vec<_>>(),
        "moved": new.iter().filter_map(|n| Some((n, was(n.0)?))).filter(|(n, o)| n.1 != o.1).map(|(n, o)| json!({"code": n.0, "label": n.2, "before": call(o.1), "category": call(n.1)})).collect::<Vec<_>>(),
    })
}

/// 場所の設定の、書き方の誤り
fn name_problem(key: &str, given: &str, sound: bool) -> Option<String> {
    let (name, by_path) = (strip(given).trim_matches('"'), ["line_target_file", "stop_reason_file"].contains(&key));
    if !by_path && name.contains(['/', '\\']) {
        return Some("はファイル名だけを入れてください(フォルダは上の欄です)".into());
    }
    let allowed: &[&str] = if sound { &sounds::SUFFIXES } else if by_path { &[".csv", ".txt", ".tsv"] } else { &[".accdb", ".mdb", ".sqlite3", ".db"] };
    let slashed = name.replace('\\', "/");
    let last = slashed.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    (!allowed.contains(&suffix(&last).to_lowercase().as_str())).then(|| format!("の拡張子は {} のどれかにしてください", allowed.join(" / ")))
}

/// 保存できないわけ(種類・文・変えようとした所)
type Stopped = (&'static str, String, Vec<&'static str>);

impl Nippou {
    fn is_admin(&self) -> bool {
        held(&self.work).admin
    }

    // ---------------------------------------------------------------- 画面
    pub(super) fn flow_now(&self, req: &Req, key: &super::store::Key, left: i64, recall: bool) -> Done<J> {
        let store = req.store()?;
        let pages = store.page_numbers(key)?;
        let worker = store.page_workers(key)?.into_iter().next().unwrap_or_default();
        let findings = if pages.is_empty() {
            0
        } else {
            let codes = self.desk.masters.stops(&self.conf, &self.copier, false).codes();
            checks::run(store, &checks::Ask { key: key.clone(), codes, admin: false, skip: false, screen: None })?.findings.len()
        };
        let unsent = store.unsent_shifts()?.iter().filter(|k| *k == key).count();
        Ok(around::flow(&around::Progress { worker: &worker, rows: pages.len().min(1), pages: pages.len(), findings, unsent, recall, left: (left >= 0).then_some(left), warn: WARN_MINUTES }))
    }

    pub(super) fn split_buttons(&self) -> J {
        let data = self.conf.user.load_all();
        SPLITS.iter().map(|(lot, which, name)| {
            let key = if *lot { "time_split_lot_enabled" } else { "time_split_shift_enabled" };
            let (mine, shared) = (user_settings::terminal_value(key, &data), distribution::value(&self.conf.dist, key));
            let origin = match (mine, &shared) { (Some(m), Some(s)) if crate::pyjson::py_eq(m, s) => "site", (Some(_), _) => "terminal", (None, Some(_)) => "site", _ => "" };
            json!({"which": which, "name": name, "enabled": self.time_split(*lot), "origin": origin})
        }).collect()
    }

    fn settings_page(&self, req: &Req) -> Out {
        let (admin, recall, day) = { let w = held(&self.work); (w.admin, w.recall.clone(), w.day_shift()) };
        let store = req.store()?;
        let mut waiting: Vec<_> = Vec::new();
        for key in store.unsent_shifts()? {
            if !waiting.contains(&key) {
                waiting.push(key);
            }
        }
        let now = self.current(req)?;
        let state = self.settings_state(req.now);
        let mut badges = state["tab_badges"].as_object().cloned().unwrap_or_default();
        let errors = self.diary.events().open_errors(2, req.now.date());
        if errors > 0 {
            badges.insert("logs".into(), json!({"level": "ng", "text": format!("エラー{errors}件")}));
        }
        if !waiting.is_empty() && !badges.contains_key("output") {
            badges.insert("output".into(), json!({"text": format!("共有へ未送信 {}直ぶん", waiting.len())}));
        }
        let mut times = Map::new();
        for row in store.shift_rows()?.iter().filter(|r| r.lines.is_empty()) {
            times.insert(row.key.clone(), json!([row.start, row.end]));
        }
        let groups: Vec<J> = each(&TEXTS, "groups").map(|g| json!({"key": g[0], "label": g[1], "rows": g[2].as_array().into_iter().flatten().filter_map(J::as_str).map(|k| &state["path_map"][k]).collect::<Vec<_>>()})).collect();
        let tabs: Vec<J> = each(&TEXTS, "tabs").map(|t| {
            let (mut t, lock) = (t.clone(), !text(t, "lock").is_empty());
            (t["locked"], t["needs_lock"]) = ((lock && !admin).into(), lock.into());
            t
        }).collect();
        let stops = self.desk.masters.stops(&self.conf, &self.copier, false);
        let kinds = split::stop_kinds(stops.reasons.iter().flatten().map(|r| (r.code.as_str(), r.label.as_str())));
        let more = json!({
            "admin": admin, "editor": self.editor(), "recall": {"active": recall.active, "report_date": recall.date, "line": recall.line, "shift": recall.shift, "page": recall.page}, "lines": DEFINITIONS.iter().map(|d| d.official).collect::<Vec<_>>(),
            "flow": self.flow_now(req, &now.key, now.clock.minutes_left(req.now, day), recall.active)?, "pending_count": waiting.len(), "pending_current": waiting.contains(&now.key), "pending_previous": waiting.iter().filter(|k| **k != now.key).count(),
            "current_text": strip(&format!("{} {}", now.key.0, now.key.2)), "backup": self.desk.backup_status(), "shift_times": times, "shift_defaults": BASE.map(|(_, name, start, end)| format!("{name} {start}-{end}")).join(" / "),
            "time_split": self.time_split(false) || self.time_split(true), "time_split_buttons": self.split_buttons(), "time_split_factors": split::Factors::read(&self.conf.get("time_split_factors").unwrap_or_default()).json(), "time_split_stops": kinds.json(),
            "gw_record_format": self.gw_format().0, "gw_record_formats": FORMATS.iter().map(|(k, v)| (k.to_string(), J::from(*v))).collect::<Map<_, _>>(), "csv_check": self.csv_check(), "csv_maker": self.csv_maker(),
            "log_write_dir": log_names::tool_dir(&self.conf.log_dir()).display().to_string(), "paths": state["paths"], "path_map": state["path_map"], "keys": TEXTS["keys"], "path_groups": groups, "files": state["files"], "tabs": tabs,
            "default_tab": TEXTS["default_tab"], "tab_badges": badges, "state": state,
            "diagnostics": {"app_root": self.setup.dir.display().to_string(), "local_root": self.conf.local.display().to_string(), "sqlite": self.conf.sqlite_path().display().to_string(), "user_config": self.conf.user.path().display().to_string(),
                "access_db": self.conf.access_db().display().to_string(), "access_backend": self.conf.backend(), "config_error": self.app.load_error, "version_problem": version_problem(&self.app.version(), "1.0.0")},
        });
        self.page(req, "settings.html", "settings", self.ribbon(req)?, more)
    }

    // ---------------------------------------------------------------- 集計CSV の作り方・照合
    pub(super) fn csv_maker(&self) -> J {
        json!({"chosen": if self.conf.text_as_is("csv_maker") == "python" { "python" } else { "rust" }, "available": !self.setup.exe.is_empty(), "maker": "", "why": ""})
    }
    pub(super) fn csv_check(&self) -> J {
        let path = log_names::tool_dir(&self.conf.local.join("logs")).join(format!("nippou_集計CSVの照合_{}.jsonl", log_names::safe(&self.diary.terminal)));
        let raw = std::fs::read(&path).unwrap_or_default();
        let all: Vec<J> = crate::event_log::split_lines(&String::from_utf8_lossy(&raw)).filter_map(|l| crate::pyjson_read::loads(l).ok()).filter(|r| ["同じ", "違う", "比べていない"].iter().any(|k| r["result"] == *k)).collect();
        let (skips, mut done): (Vec<&J>, Vec<&J>) = all.iter().partition(|r| r["result"] == "比べていない");
        let core = done.last().map_or("", |r| text(r, "core"));
        done.retain(|r| text(r, "core") == core);
        let of = |r: &J| (r["date"].clone(), r["line"].clone());
        let once = |rows: &[&J]| rows.iter().fold(Vec::new(), |mut out, r| { if !out.contains(&of(r)) { out.push(of(r)) } out });
        let (days, wrong) = (once(&done), done.iter().filter(|r| r["result"] == "違う").collect::<Vec<_>>());
        let never: Vec<&J> = once(&skips).into_iter().filter(|k| !days.contains(k)).filter_map(|k| skips.iter().rev().find(|r| of(r) == k).copied()).collect();
        let recent: Vec<J> = wrong.iter().rev().take(5).map(|r| {
            let places: Vec<String> = each(r, "diffs").take(3).map(|d| format!("{} {}行目「{}」", word_of(d, "file"), word_of(d, "row"), word_of(d, "column"))).collect();
            let more = r["count"].as_i64().unwrap_or(0) - places.len() as i64;
            json!({"date": text(r, "date"), "line": text(r, "line"), "text": places.join("、") + &if more > 0 { format!(" ほか{more}か所") } else { String::new() }})
        }).collect();
        json!({"enabled": self.conf.get("csv_check_enabled") != Some(J::Bool(false)), "available": !self.setup.exe.is_empty(), "core": core, "days": days.len(), "differences": wrong.len(), "enough": 20, "ready": days.len() >= 20 && wrong.is_empty(),
            "last": done.last().map_or_else(String::new, |r| text(r, "at").replace('T', " ")), "recent": recent, "skipped": never.len(), "skipped_why": never.last().map_or("", |r| text(r, "why")), "path": path.display().to_string()})
    }

    // ---------------------------------------------------------------- 場所
    fn save_paths(&self, req: &Req) -> Out {
        let body = req.body();
        let sound_keys = sounds::SOUNDS.iter().map(|s| format!("sound_file_{}", s.key));
        let given: Vec<(String, String)> = PATH_KEYS.iter().map(|k| k.to_string()).chain(sound_keys).filter(|k| body.contains_key(k)).map(|k| { let v = word(&body, &k); (k, v) }).collect();
        if given.is_empty() {
            return Ok(refuse(400, "empty", "変える項目がありません"));
        }
        let mut names: Vec<&str> = given.iter().map(|g| g.0.as_str()).collect();
        names.sort_unstable();
        let names = names.join(",");
        match self.keep_paths(given, &word(&body, "password")) {
            Ok(message) => {
                button("save_paths", "", &names);
                let mut v = self.settings_state(req.now);
                v["message"] = message.into();
                Ok(say(200, &v))
            }
            Err((code, message, changing)) => {
                let status = match code { "need_password" => 403, "settings_unreadable" => 503, _ => 400 };
                Ok(say(status, &json!({"error": {"code": code, "message": message}, "changing": changing})))
            }
        }
    }

    fn keep_paths(&self, mut given: Vec<(String, String)>, password: &str) -> Result<String, Stopped> {
        let bad = |message: String| ("bad_input", message, vec![]);
        // 名前の決まっているファイルは、フォルダだけを入れてもよい
        for (key, value) in &mut given {
            let fixed = fields().find(|f| f["key"] == key.as_str()).map_or("", |f| text(f, "fixed"));
            let t = strip(value);
            if !fixed.is_empty() && !t.is_empty() && suffix(&pyos::file_name(Path::new(&path_text(t)))).is_empty() {
                *value = path_text(&Path::new(&path_text(t)).join(fixed).to_string_lossy());
            }
        }
        for (key, value) in given.iter().filter(|g| !strip(&g.1).is_empty()) {
            let sound = key.strip_prefix("sound_file_").and_then(sounds::spec);
            if sound.is_some() && strip(value) == SOUND_OFF {
                continue;
            }
            if sound.is_some() || fields().any(|f| f["key"] == key.as_str() && f["file"] == true) {
                if let Some(why) = name_problem(key, value, sound.is_some()) {
                    let label = sound.map_or_else(|| field_label(key).to_string(), |s| format!("「{}」の音声ファイル名", s.texts(WARN_MINUTES, AUTO_MINUTES).0));
                    return Err(bad(format!("{label}{why}")));
                }
            } else if self.conf.resolve(value).is_none() {
                return Err(bad(format!("{}の書き方が正しくありません: 道が空です", field_label(key))));
            }
        }
        let stored = self.conf.user.load_all();
        let before = |key: &str| stored.get(key).and_then(J::as_str).map_or("", strip);
        let changing: Vec<&str> = fields().filter(|f| given.iter().any(|(k, v)| f["key"] == k.as_str() && strip(v) != before(k))).map(|f| text(f, "label")).collect();
        if !changing.is_empty() && !self.is_admin() {
            match self.key_fits(password) {
                Ok(true) => log::info(VIEW, &format!("参照パスを変えます(管理者パスワード確認済み): {}", changing.join(" / "))),
                Ok(false) => {
                    log::warn(VIEW, &format!("参照パスの変更を断りました(管理者パスワード): {}", changing.join(" / ")));
                    return Err(("need_password", format!("{}を変えるには管理者パスワードが要ります。", changing.join(" と ")), changing));
                }
                Err(why) => {
                    log::warn(VIEW, &format!("参照パスの変更を断りました(設定ファイルを読めない): {why}"));
                    return Err(("settings_unreadable", unread_text(&why), changing));
                }
            }
        }
        let moved = given.iter().find(|g| g.0 == "log_dir").is_some_and(|g| strip(&g.1) != before("log_dir"));
        let values: Vec<(&str, J)> = given.iter().map(|(k, v)| (k.as_str(), strip(v).into())).collect();
        self.conf.try_keep(&values).map_err(|why| (if why.contains("読めませんでした") { "settings_unreadable" } else { "bad_input" }, format!("設定ファイルに書けなかったので、保存していません({why})。"), vec![]))?;
        let mut names: Vec<&str> = values.iter().map(|v| v.0).collect();
        names.sort_unstable();
        log::info("nippou.user_settings", &format!("設定を保存しました: {}", names.join(", ")));
        self.look_again();
        if !moved {
            return Ok("設定を保存しました".into());
        }
        self.diary.move_to();
        let at = self.diary.status();
        Ok(match text(&at, "text_problem") {
            "" => format!("設定を保存しました。ログは {} へ書きます", parent_text(text(&at, "text_log"))),
            why => format!("設定を保存しました。ただし{why} ── この端末の logs へ書いています"),
        })
    }

    /// 場所が変わったので、写し・マスタを読み直す
    fn look_again(&self) {
        self.copier.forget(None);
        self.vc_edits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn recheck(&self, req: &Req) -> Out {
        self.copier.forget(None);
        let state = self.settings_state(req.now);
        let n = state["problems"].as_array().map_or(0, Vec::len);
        button("recheck_paths", "", &format!("{n}件"));
        Ok(say(200, &json!({"problems": state["problems"], "message": if n == 0 { "読み直しました。困りごとはありません".to_string() } else { format!("読み直しました。{n}件 見つかりません") }})))
    }

    // ---------------------------------------------------------------- 権限・直の時刻・鍵
    fn read_again(&self, _: &Req) -> Out {
        let status = self.rights.apply(&self.conf, &self.copier, &self.me, &mut held(&self.work));
        button("access_rights_reload", "", &status.summary());
        let mut v = self.access_view();
        v["line_now"] = held(&self.work).terminal_line.clone().into();
        v["message"] = if status.applied.is_empty() { format!("アクセス権限: {}", status.summary()) } else { status.applied }.into();
        Ok(say(200, &v))
    }

    fn sync_shift(&self, req: &Req) -> Out {
        button("sync_shift_times", "", "");
        match req.store().and_then(|store| self.times.reload(&self.conf, &self.copier, store, req.now)) {
            Ok(Some(times)) => Ok(say(200, &json!({"count": times.len(), "times": times.iter().map(|(k, s, e)| (k.clone(), json!([s, e]))).collect::<Map<_, _>>(), "message": format!("時間マスタを取り込みました({}件)", times.len())}))),
            Ok(None) => Ok(refuse(502, "import_failed", &format!("時間マスタを取り込めませんでした。{} を確認してください。", self.conf.transmission().display()))),
            Err(why) => {
                log::error(NAME, &format!("時間マスタの取り込みで予期しないエラーが発生しました\n{why}"));
                Ok(refuse(500, "import_failed", &format!("取り込みに失敗しました: {why}")))
            }
        }
    }

    fn change_word(&self, req: &Req) -> Out {
        let (body, shared) = (req.body(), distribution::value(&self.conf.dist, admin_password::KEY));
        let (shared, current) = (shared.as_ref().and_then(J::as_str), word(&body, "current"));
        let done = if body.get("reset").is_some_and(crate::pyjson::truthy) {
            admin_password::reset(&self.conf.user, shared, FIRST, &current)
        } else {
            admin_password::change(&self.conf.user, shared, FIRST, &current, &word(&body, "new"), &word(&body, "confirm"), &admin_password::salt())
        };
        match done {
            Ok(message) => {
                let mut v = self.settings_state(req.now);
                v["message"] = message.into();
                Ok(say(200, &v))
            }
            Err(no) => Ok(refuse(match no.reason { "settings_unreadable" => 503, "write_failed" => 500, _ => 400 }, no.reason, &no.message)),
        }
    }

    // ---------------------------------------------------------------- 配布設定
    fn dist_key(&self, req: &Req, what: &str) -> Result<(), Refused> {
        if self.is_admin() {
            return Ok(());
        }
        match self.key_fits(&word(&req.body(), "password")) {
            Ok(true) => Ok(()),
            Ok(false) => Err(("need_password", format!("{what}には管理者パスワードが要ります。"))),
            Err(why) => {
                log::warn(DIST, &format!("{what}を断りました(設定ファイルを読めない): {why}"));
                Err((distribution::UNREADABLE, unread_text(&why)))
            }
        }
    }

    fn dist_reply(&self, req: &Req, done: Result<String, Refused>) -> Out {
        match done {
            Ok(message) => {
                self.copier.forget(None);
                let mut v = self.settings_state(req.now);
                let alert = each(&v["distribution"], "warnings").any(|w| w["level"] == "alert");
                v["message"] = (message + if alert { " ── ただし、このまま配ると困ることがあります(赤い札)" } else { "" }).into();
                Ok(say(200, &v))
            }
            Err((code, message)) => Ok(refuse(match code { "need_password" => 403, distribution::FAILED => 500, distribution::UNREADABLE => 503, _ => 400 }, code, &message)),
        }
    }

    fn dist_export(&self, req: &Req) -> Out {
        let body = req.body();
        let list = |v: Option<&J>| v.and_then(J::as_array).and_then(|all| all.iter().map(|x| x.as_str().map(String::from)).collect::<Option<Vec<_>>>());
        let (Some(items), Some(files)) = (list(body.get("items")), if body.contains_key("files") { list(body.get("files")) } else { Some(vec![]) }) else { return Ok(refuse(400, "bad_input", "入れる項目の形が違います。")) };
        button("distribution_export", "", &[&items[..], &files[..]].concat().join(","));
        let (now, version) = (req.now.format("%Y-%m-%d %H:%M").to_string(), self.app.version());
        let done = self.dist_key(req, "配布設定を書き出す").and_then(|()| {
            distribution::export(&self.conf.dist, &Terminal { settings: &self.conf.user, sounds: self.own_sounds(), sound_dir: self.conf.sound_dir(), pc: &pyos::host_name(), version: &version, now: &now }, &items, &files)
        });
        self.dist_reply(req, done)
    }

    // ---------------------------------------------------------------- ライン毎目標
    fn target_template(&self, _: &Req) -> Out {
        if !self.is_admin() {
            return Ok(not_admin("見本の書き出し"));
        }
        let (target, found) = (self.conf.line_target(), self.desk.masters.targets(&self.conf, &self.copier));
        let lines: Vec<String> = LINE_NAMES.iter().map(|n| format!("{n},{}", goal_text(found.of(n).unwrap_or(0.0)))).collect();
        let body = format!("{BOM}# ライン毎目標(45度線) ── 1日あたりの枚数\r\n# 行頭 # は覚え書き。空行は飛ばします\r\n# 目標を引かないラインは、行ごと消すか 0 にしてください\r\n{}\r\n", lines.join("\r\n"));
        let there = target.exists();
        let out = if there { swapped(&target, ".見本.csv") } else { target };
        if let Err(why) = put(&out, &body) {
            return Ok(not_written("目標の見本", &out, &why));
        }
        let shown = out.display().to_string();
        button("line_target_template", "", &shown);
        let note = if there { " (いまのファイルは残してあります。中身を移し替えてください)" } else { "" };
        Ok(say(200, &json!({"path": shown, "message": format!("見本を出しました: {shown}{note}")})))
    }

    fn target_reload(&self, _: &Req) -> Out {
        button("line_targets_reload", "", "");
        let v = self.target_view();
        let bad = v["problems"].as_array().map_or(0, Vec::len);
        let told = if v["error"] != "" {
            format!("読み直しましたが、読めませんでした: {}", text(&v, "error"))
        } else if v["exists"] != true {
            format!("{} はまだありません(目標線は出ません)", text(&v, "source"))
        } else {
            format!("読み直しました。{}ラインに目標が入っています{}", v["count"], if bad > 0 { format!("(読めなかった行が {bad}行)") } else { String::new() })
        };
        Ok(say(200, &json!({"targets": v, "message": told})))
    }

    fn target_upload(&self, req: &Req) -> Out {
        if !self.is_admin() {
            return Ok(not_admin("目標CSVの取り込み"));
        }
        let form = req.ask.form();
        let (name, raw) = match sent_file(&form) { Ok(f) => f, Err(no) => return Ok(no) };
        let found = Targets::parse(&loose_text(raw), name.into(), "CSV");
        if found.values.is_empty() {
            let why = found.problems.first().map_or("行がありません", |p| &p.reason);
            return Ok(refuse(422, "no_rows", &format!("{name} から目標を読めませんでした({why})。「ライン名,目標」の形で書いてください")));
        }
        let (target, n) = (self.conf.line_target(), found.values.len());
        let shown = target.display().to_string();
        let mut v = json!({"file": name, "rows": found.values.iter().map(|(n, x)| json!({"line": n, "text": goal_text(*x)})).collect::<Vec<_>>(), "dest": shown, "applied": false,
            "problems": found.problems.iter().map(|p| json!({"line_no": p.line_no, "text": p.text, "reason": p.reason})).collect::<Vec<_>>()});
        if !agreed(&form) {
            let bad = if found.problems.is_empty() { String::new() } else { format!("(読めなかった行が {}行)", found.problems.len()) };
            v["message"] = format!("{name}: {n}ラインぶん読めました。「決定」で {shown} を書き換えます{bad}").into();
            return Ok(say(200, &v));
        }
        if let Err(why) = put(&target, &os_text(&(BOM.to_string() + &found.csv(text(&TEXTS, "target_note"))))) {
            return Ok(not_written("目標CSV", &target, &why));
        }
        button("line_targets_upload", "", &format!("{name}/{n}"));
        (v["applied"], v["targets"]) = (true.into(), self.target_view());
        v["message"] = format!("{shown} を書き換えました({n}ライン)。次にグラフを開いたときから効きます").into();
        Ok(say(200, &v))
    }

    /// マスタの目標を、CSV に写す
    fn target_import(&self, req: &Req) -> Out {
        if !self.is_admin() {
            return Ok(not_admin("目標の取り込み"));
        }
        button("import_line_targets", "", "");
        let (target, found) = (self.conf.line_target(), self.desk.masters.master_targets(&self.conf, &self.copier));
        let n = found.values.len();
        if n == 0 {
            let why = found.problems.first().map_or("行がありません", |p| &p.reason);
            return Ok(refuse(502, "import_failed", &format!("マスタから読めませんでした({why})。{} を確かめてください。", self.conf.material().display())));
        }
        if let Err(why) = put(&target, &os_text(&(BOM.to_string() + &found.csv(text(&TEXTS, "target_note"))))) {
            log::error(NAME, &format!("ライン毎目標の取り込みで予期しないエラーが発生しました\n{why}"));
            return Ok(refuse(500, "import_failed", &format!("取り込みに失敗しました: {why}")));
        }
        log::info(TARGETS, &format!("ライン毎目標を取り込みました path={} 件数={n}", target.display()));
        let mut v = self.settings_state(req.now);
        v["message"] = format!("マスタから取り込みました({n}件)。書き出し先: {}", target.display()).into();
        Ok(say(200, &v))
    }

    // ---------------------------------------------------------------- 停止内訳
    fn stop_template(&self, _: &Req) -> Out {
        let (target, now) = (self.conf.stop_reason_csv(), self.desk.masters.stops(&self.conf, &self.copier, false));
        let body = BOM.to_string() + &stop_csv(now.reasons.each_ref().map(|rows| rows.iter().filter(|r| !r.code.is_empty()).map(|r| (r, "")).collect()));
        let there = match file_state(&target) { Ok(there) => there, Err(e) => return Ok(refuse(503, "unreadable", &format!("{e}(見本は書いていません)"))) };
        let out = if there { swapped(&target, ".見本.csv") } else { target };
        if let Err(why) = put(&out, &body) {
            return Ok(not_written("停止内訳の見本", &out, &why));
        }
        let shown = out.display().to_string();
        button("stop_reason_template", "", &shown);
        let note = if there { "(いまのファイルは残してあります。書き換えたら「CSVから読む」で渡してください)" } else { "(このファイルをメモ帳で直せば、次に日報入力を開いたときから効きます)" };
        Ok(say(200, &json!({"path": shown, "reasons": self.stop_view(), "message": format!("見本を出しました: {shown} {note}")})))
    }

    fn stop_reload(&self, _: &Req) -> Out {
        button("stop_reasons_reload", "", "");
        let v = self.stop_view();
        let bad = v["problems"].as_array().map_or(0, Vec::len);
        let told = if v["error"] != "" {
            format!("読み直しましたが、CSVを読めませんでした: {}", text(&v, "error"))
        } else if v["exists"] != true {
            format!("{} はまだありません(伝送用ファイルの表をそのまま使っています)", text(&v, "source"))
        } else {
            format!("読み直しました。{}分類をCSVから、合わせて {}件の理由を使っています{}", v["csv_count"], v["count"], if bad > 0 { format!("(使えなかった行が {bad}行)") } else { String::new() })
        };
        Ok(say(200, &json!({"reasons": v, "message": told})))
    }

    fn stop_upload(&self, req: &Req) -> Out {
        let form = req.ask.form();
        let (name, raw) = match sent_file(&form) { Ok(f) => f, Err(no) => return Ok(no) };
        let found = parse_csv(loose_text(raw).as_bytes());
        let n: usize = found.reasons.iter().map(Vec::len).sum();
        if n == 0 {
            let why = found.problems.first().map_or("行がありません", |p| &p.reason);
            return Ok(refuse(422, "no_rows", &format!("{name} から停止内訳を読めませんでした({why})。「分類,内訳番号,内訳」の形で書いてください")));
        }
        let (target, now) = (self.conf.stop_reason_csv(), self.desk.masters.stops(&self.conf, &self.copier, false));
        let (shown, before) = (target.display().to_string(), now.reasons.each_ref());
        let after: [&Vec<Reason>; 3] = std::array::from_fn(|i| if found.reasons[i].is_empty() { before[i] } else { &found.reasons[i] });
        let groups: Vec<J> = each(&TEXTS, "stop_groups").zip(&found.reasons).map(|(g, rows)| json!({"category": g["category"], "call": g["call"], "number": g["number"], "count": rows.len(), "from_master": rows.is_empty()})).collect();
        let bad = csv_problems(&found.problems, true);
        let mut v = json!({"file": name, "dest": shown, "groups": groups, "diff": stop_diff(&before, &after), "problems": bad, "warnings": csv_problems(&found.problems, false), "applied": false});
        if !agreed(&form) {
            let more = if bad.is_empty() { String::new() } else { format!("(使えない行が {}行)", bad.len()) };
            v["message"] = format!("{name}: {n}件 読めました。「決定」で {shown} を書き換えます{more}").into();
            return Ok(say(200, &v));
        }
        let there = match file_state(&target) { Ok(there) => there, Err(e) => return Ok(refuse(503, "unreadable", &format!("{e}(書き換えていません)"))) };
        let mut kept = String::new();
        let keep = || -> Result<String, String> {
            let previous = swapped(&target, ".前回.csv");
            std::fs::read(&target).map_err(|e| open_text(&e, &target)).and_then(|old| std::fs::write(&previous, old).map_err(|e| open_text(&e, &previous)))?;
            Ok(previous.display().to_string())
        };
        let body = BOM.to_string() + &stop_csv(std::array::from_fn(|i| found.reasons[i].iter().zip(found.notes[i].iter().map(String::as_str)).collect()));
        let done = if there { keep().map(|at| kept = at) } else { Ok(()) };
        if let Err(why) = done.and_then(|()| put(&target, &body)) {
            return Ok(not_written("停止内訳CSV", &target, &why));
        }
        button("stop_reasons_upload", "", &format!("{name}/{n}件"));
        let more = if kept.is_empty() { String::new() } else { format!("。前のファイルは {kept} に残しました") };
        (v["applied"], v["kept"], v["reasons"]) = (true.into(), kept.into(), self.stop_view());
        v["message"] = format!("{shown} を書き換えました({n}件)。次に日報入力を開いたときから効きます{more}").into();
        Ok(say(200, &v))
    }
}

/// 記録の中の値を、字に
fn word_of(v: &J, name: &str) -> String {
    if v[name].is_null() { String::new() } else { crate::pyjson::py_str(&v[name]) }
}
