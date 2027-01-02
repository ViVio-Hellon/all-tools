//! 入口の画面の道。元: `portal/web.py`

use std::path::Path;

use serde_json::{json, Map, Value as J};

use super::catalog::Me;
use super::desk::{me, Portal};
use super::guide::{line_of, KEY_LINE};
use super::guide_rules;
use super::rules::{self, Rule};
use super::settings::{self, RUST_TOOLS, THEMES};
use super::shared::{self, Cells, Places, Source};
use super::ship::Outcome;
use super::{access_guide, catalog, Stop};
use crate::admin_password::{self, ITERATIONS, MIN_LENGTH};
use crate::http::{self, Answer, Ask};
use crate::log;
use crate::pyjson::{py_str, text_or_empty, truthy};
use crate::pynum::{is_space, py_int, strip};
use crate::pystr::head;
use crate::remote_stop::Refused;
use crate::ui_memory;

const WEB: &str = "portal.web";
type Body = Map<String, J>;
type Done = Result<Answer, Stop>;

fn ok(v: J) -> Done {
    Ok(Answer::json(200, &v))
}

pub fn no(status: u16, code: &str, message: &str) -> Answer {
    Answer::json(status, &json!({"ok": false, "error": {"code": code, "message": message}}))
}

/// `str(body.get(key, ""))`
fn text(body: &Body, key: &str) -> String {
    body.get(key).map_or_else(String::new, py_str)
}

fn trimmed(body: &Body, key: &str) -> String {
    strip(&text(body, key)).into()
}

/// Python の `int(値)`
fn whole(v: Option<&J>) -> Option<i64> {
    match v? {
        J::Bool(b) => Some(*b as i64),
        J::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        J::String(t) => py_int(t),
        _ => None,
    }
}

/// 2つの辞書をつなぐ(後のほうが勝つ)
fn joined(mut a: J, b: J) -> J {
    if let (J::Object(a), J::Object(b)) = (&mut a, b) {
        a.extend(b);
    }
    a
}

/// その道で使える呼び方
fn methods(path: &str) -> &'static [&'static str] {
    match path {
        "/" | "/api/health" | "/api/close-ask" | "/api/tabs" | "/api/control" | "/api/settings" | "/api/notice/due" | "/api/notice/checks" | "/api/notice/settings"
        | "/api/tools/status" | "/api/remote-stop" | "/api/remote-stop/screen" => &["GET"],
        "/api/alive" | "/api/close-answer" | "/api/log/client" | "/api/settings/auth" | "/api/settings/password" | "/api/settings/theme" | "/api/settings/first-contact"
        | "/api/settings/engine" | "/api/settings/location" | "/api/distribution/export" | "/api/distribution/export-all" | "/api/distribution/remove" | "/api/distribution/reapply"
        | "/api/rights/sync" | "/api/rights/create-table" | "/api/rights/add" | "/api/rights/save" | "/api/rights/delete" | "/api/notice/ack" | "/api/notice/add" | "/api/notice/save"
        | "/api/notice/delete" | "/api/notice/import-old" | "/api/notice/line" | "/api/remote-stop/start" | "/api/remote-stop/clear" | "/api/remote-stop/flushed" | "/api/shutdown" => &["POST"],
        path if opens(path).is_some() => &["POST"],
        _ => &[],
    }
}

/// `/api/tools/<ツール>/open`
fn opens(path: &str) -> Option<&str> {
    path.strip_prefix("/api/tools/")?.strip_suffix("/open").filter(|id| !id.is_empty() && !id.contains('/'))
}

impl Portal {
    /// 守り。通してよければ `None`
    fn guard(&self, ask: &Ask) -> Option<Answer> {
        let host = ask.head("host");
        if !["127.0.0.1", "localhost", "app.localhost"].contains(&host.split(':').next().unwrap_or("")) {
            log::warn(WEB, &format!("Host不一致で拒否: {host}"));
            return Some(no(400, "bad_host", "このアドレスからは利用できません"));
        }
        if !ask.path.starts_with("/api/") {
            return None;
        }
        let site = ask.head("sec-fetch-site");
        if !["", "same-origin", "none"].contains(&site) {
            log::warn(WEB, &format!("別のページからの要求を拒否: {site} {}", ask.path));
            return Some(no(403, "cross_origin", "別のページからは利用できません"));
        }
        if ["/api/health", "/api/alive"].contains(&ask.path.as_str()) {
            return None;
        }
        let given = Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).or_else(|| ask.arg("t")).unwrap_or("");
        (!http::same(given, &self.setup.token)).then(|| no(401, "bad_token", "この画面は無効になりました。日報複合ツールを開き直してください"))
    }

    pub(super) fn route(&self, ask: &Ask) -> Answer {
        if let Some(refused) = self.guard(ask) {
            return refused;
        }
        if ask.path == ui_memory::PATH {
            let (status, v) = ui_memory::respond(&self.memory, ask);
            return Answer::json(status, &v);
        }
        let known = methods(&ask.path);
        if known.is_empty() {
            return http::not_found();
        }
        if !known.contains(&ask.method.as_str()) {
            return http::not_allowed();
        }
        self.door(ask, &ask.fields()).unwrap_or_else(|e| match e {
            Stop::Unreadable(why) => {
                log::warn(WEB, &format!("この端末の設定ファイルを読めないため断りました: {} {}: {why}", ask.method, ask.path));
                no(503, "settings_unreadable", &why)
            }
            Stop::Broken(why) => {
                log::error(WEB, &format!("要求を処理できませんでした: {} {}: {why}", ask.method, ask.path));
                http::broken()
            }
        })
    }

    fn door(&self, ask: &Ask, body: &Body) -> Done {
        match ask.path.as_str() {
            "/" => self.shell(),
            "/api/health" => ok(json!({"app_id": self.conf.text("app_id"), "version": self.conf.version(), "display_name": self.conf.text("display_name"), "edition": self.setup.view,
                                       "app_root": self.setup.bundle.display().to_string(), "pid": std::process::id(), "ready": true})),
            "/api/alive" => {
                let body = ask.json(true).and_then(|b| b.as_object().cloned()).unwrap_or_default();
                self.screens.beat(head(&body.get("page").map_or_else(String::new, text_or_empty), 64), body.get("leaving").is_some_and(truthy), body.get("hidden").is_some_and(truthy));
                ok(json!({"ok": true}))
            }
            // 画面に「閉じてよいか」を頼むのは exe(`core/src/browser.rs`)。ここでは頼みが出ることは無い
            "/api/close-ask" => ok(json!({"ok": true, "seq": 0})),
            "/api/close-answer" => {
                let state = body.get("state").map_or_else(String::new, text_or_empty);
                if !["working", "ok", "refused"].contains(&state.as_str()) {
                    return Ok(no(400, "bad_state", "返事が読めません"));
                }
                log::info(WEB, &format!("画面の返事: {state} (頼み {})", body.get("seq").map_or_else(|| "None".into(), py_str)));
                ok(json!({"ok": true, "stopping": false, "message": "頼みは取り下げられていました"}))
            }
            "/api/log/client" => {
                let message = text(body, "message").replace('\n', " ");
                let place = text(body, "where");
                let place = if place.is_empty() { place } else { format!("({})", head(&place, 300)) };
                let message = head(&message, 2000);
                match body.get("level").and_then(J::as_str) {
                    Some("error") => log::error(WEB, &format!("画面のエラー: {message}{place}")),
                    _ => log::info(WEB, &format!("画面: {message}{place}")),
                }
                ok(json!({"ok": true}))
            }
            "/api/tabs" => self.tabs(),
            "/api/control" => self.control(),
            "/api/settings" => ok(self.view()),
            "/api/settings/auth" => self.unlock(body),
            "/api/settings/password" => self.change_password(body),
            "/api/settings/theme" => self.change_theme(body),
            "/api/settings/first-contact" => self.change_first_contact(body),
            "/api/settings/engine" => self.change_engine(body),
            "/api/settings/location" => self.change_location(body),
            "/api/distribution/export" => self.shipping(|| self.ship.export(None)),
            "/api/distribution/remove" => self.shipping(|| Ok(self.ship.remove())),
            "/api/distribution/reapply" => self.shipping(|| self.ship.reapply()),
            "/api/distribution/export-all" => {
                if let Some(refused) = self.need_admin() {
                    return Ok(refused);
                }
                let done = self.ship.export_all();
                ok(joined(joined(json!({"ok": true, "message": done["message"]}), self.view()), json!({"all_ok": done["ok"], "exported": done["results"]})))
            }
            "/api/rights/sync" => {
                let done = self.rights.sync(true)?;
                ok(joined(json!({"ok": true, "sync": done.to_json()}), self.view()))
            }
            "/api/rights/create-table" => self.write_rights(shared::create_table, "タブ表示権限の表を作りました"),
            "/api/rights/add" => {
                let row = self.rights_row(body, None);
                match no_condition(&row) {
                    Some(refused) => Ok(refused),
                    None => self.write_rights(|path| shared::insert(path, row), "タブ表示権限に1行足しました"),
                }
            }
            "/api/rights/save" => {
                let was = body.get("was").and_then(J::as_object);
                let before = was.and_then(|w| w.get("tabs")).map_or_else(String::new, text_or_empty);
                let row = self.rights_row(body, Some(&before));
                if let Some(refused) = no_condition(&row) {
                    return Ok(refused);
                }
                let Some(key) = whole(body.get("key")) else { return Ok(no_key()) };
                self.write_rights(|path| shared::update(path, key, row, &seen_row(was)), "タブ表示権限を直しました")
            }
            "/api/rights/delete" => {
                let Some(key) = whole(body.get("key")) else { return Ok(no_key()) };
                self.write_rights(|path| shared::delete(path, key, &seen_row(body.get("was").and_then(J::as_object))), "タブ表示権限から1行消しました")
            }
            "/api/notice/due" => ok(match self.guide.due() {
                Ok(due) => {
                    let mut v = joined(json!({"ok": true}), due.to_json());
                    if due.notice.is_some_and(|n| n.pick_worker) {
                        v["roster"] = self.guide.roster();
                    }
                    v
                }
                Err(why) => {
                    log::error(WEB, &format!("案内表示を確かめられませんでした: {why}"));
                    json!({"ok": true, "notice": null})
                }
            }),
            "/api/notice/ack" => self.press_notice(body),
            "/api/notice/checks" => {
                let days = ask.arg("days").map_or(Some(14), py_int).map_or(14, |d| d.clamp(1, 62));
                let line = self.guide.terminal_line();
                let rows = self.guide.checks(&line.line, days)?;
                let missed = rows.iter().filter(|r| r["acked"] == false && r["now"] == false).count();
                ok(json!({"ok": true, "line": self.guide.choice_json(&line), "days": days, "rows": rows, "missed": missed}))
            }
            "/api/notice/settings" => ok(joined(json!({"ok": true}), self.guide.view())),
            "/api/notice/add" => match self.notice_row(body) {
                Err(refused) => Ok(refused),
                Ok(row) => self.write_notice(|path| self.guide.insert(path, &row).map(|_| None), "案内表示に1行足しました"),
            },
            "/api/notice/save" => {
                let row = match self.notice_row(body) {
                    Err(refused) => return Ok(refused),
                    Ok(row) => row,
                };
                let Some(key) = whole(body.get("key")) else { return Ok(no_key()) };
                self.write_notice(|path| self.guide.update(path, key, &row, &given_row(body)).map(|_| None), "案内表示を直しました")
            }
            "/api/notice/delete" => {
                let Some(key) = whole(body.get("key")) else { return Ok(no_key()) };
                self.write_notice(|path| self.guide.delete(path, key, &given_row(body)).map(|_| None), "案内表示から1行消しました")
            }
            "/api/notice/import-old" => self.write_notice(|path| {
                let n = self.guide.import_old(path, false)?;
                Ok(Some(if n > 0 { format!("前の版の表から {n}行写しました") } else { "写す行はありませんでした(同じ中身の行はもうあります)".into() }))
            }, "前の版の表から写しました"),
            "/api/notice/line" => self.change_line(body),
            "/api/tools/status" => ok(json!({"ok": true, "tools": []})),
            "/api/remote-stop" => ok(joined(json!({"ok": true}), self.gate.state())),
            "/api/remote-stop/start" => {
                let pass = self.password_ok(&text(body, "password"))?;
                self.stop_reply(self.gate.issue(pass, &text(body, "reason")))
            }
            "/api/remote-stop/clear" => {
                let pass = self.password_ok(&text(body, "password"))?;
                self.stop_reply(self.gate.clear(pass))
            }
            "/api/remote-stop/screen" => {
                let unsaved = ask.arg("unsaved").map(|t| json!(t));
                ok(joined(json!({"ok": true}), self.gate.remote.for_screen(true, ask.arg("page").unwrap_or(""), unsaved.as_ref())))
            }
            "/api/remote-stop/flushed" => {
                if let Some(w) = self.gate.remote.watcher() {
                    w.hurry();
                }
                ok(json!({"ok": true}))
            }
            "/api/shutdown" => {
                if body.get("check").is_some_and(truthy) {
                    return ok(json!({"stopped": false, "can_stop": true}));
                }
                let force = body.get("force").is_some_and(truthy);
                log::info(WEB, &format!("停止要求を受け付けました (force={})", if force { "True" } else { "False" }));
                self.quit_soon();
                ok(json!({"stopped": true, "stopping": true, "message": "終了します"}))
            }
            path => self.open_tool(opens(path).unwrap_or("")),
        }
    }

    // --- 大きなタブの画面 ---

    fn shell(&self) -> Done {
        let desktop = self.setup.view == "desktop";
        let origin = |scheme: &str| if cfg!(windows) { format!("http://{scheme}.localhost") } else { format!("{scheme}://localhost") };
        let tools: Vec<J> = self.catalog.tools.iter().map(|t| joined(t.to_json(), json!({"origin": if desktop { origin(&t.scheme) } else { String::new() }}))).collect();
        let (name, version, theme, who) = (self.conf.text("display_name"), self.conf.version(), self.settings.theme(), me(&self.world.env));
        let monitoring = self.conf.get("monitoring");
        let number = |key: &str, usual: i64| whole(monitoring.get(key)).unwrap_or(usual);
        let values = json!({
            "name": name, "version": version, "edition": self.setup.view, "identity": {"label": who.label()}, "theme": theme, "access_guide": access_guide::view(),
            "shell": {"token": self.setup.token, "edition": self.setup.view, "version": version, "name": name, "tools": tools, "statusPollMs": number("status_poll_ms", 2000),
                      "healthPollMs": number("health_poll_seconds", 15) * 1000, "themeDefault": theme, "lostValues": self.lost_values()}});
        self.pages.render("shell.html", &values, &[("ui_memory_tag", self.memory.tag(&self.setup.token, ""))]).map(Answer::html).map_err(Stop::Broken)
    }

    /// 前の版のブラウザ版で、画面が覚えていた値を無くしたか(5分より前の記録があるのに、覚えのファイルが無い)
    fn lost_values(&self) -> bool {
        if (self.world.env)("ALLTOOLS_TOOL_URLS").is_none_or(|t| t.is_empty()) || self.local.join("data").join(ui_memory::FILENAME).exists() {
            return false;
        }
        let limit = super::guide::local_time((self.world.clock.wall)() - 300.0).format("%Y-%m-%d %H:%M:%S").to_string();
        let logs = std::fs::read_dir(self.local.join("logs")).into_iter().flatten().flatten().map(|f| f.path());
        logs.filter(|p| crate::pyos::file_name(p).starts_with("portal_") && p.extension().is_some_and(|e| e == "log")).any(|p| {
            let first = std::fs::read(p).map(|b| String::from_utf8_lossy(&b[..b.len().min(80)]).into_owned()).unwrap_or_default();
            let first = head(first.lines().next().unwrap_or(""), 19);
            first.starts_with("20") && first < limit.as_str()
        })
    }

    fn tabs(&self) -> Done {
        self.rights.maybe_recheck();
        self.rights.wait_first(shared::REACH + std::time::Duration::from_secs(2));
        let who = me(&self.world.env);
        let decision = self.rights.decide(&who, &self.catalog);
        let tabs: Vec<J> = decision.tabs.iter().filter_map(|t| self.catalog.by_id(t)).map(|t| t.to_json()).collect();
        ok(json!({"ok": true, "identity": who.to_json(), "tabs": tabs, "default_tab": decision.default_tab, "decision": decision.to_json(&self.catalog)}))
    }

    /// ブラウザ版の起動役が見るもの(最初に開くタブ・管理者以外停止のお願い)
    fn control(&self) -> Done {
        self.rights.wait_first(shared::REACH + std::time::Duration::from_secs(2));
        let decision = self.rights.decide(&me(&self.world.env), &self.catalog);
        let has = |t: &String| decision.tabs.contains(t);
        let first = Some(decision.default_tab.clone()).filter(has).or_else(|| {
            self.memory.values().get("alltools.lastTab").map(py_str).filter(|t| has(t) || t == "settings")
        }).or_else(|| decision.tabs.first().cloned()).unwrap_or_default();
        let asked = self.gate.remote.watcher().is_some_and(|w| w.screen_state().is_some());
        ok(json!({"ok": true, "first": first, "first_contact_min": self.settings.first_contact(), "admin_stop": asked}))
    }

    fn open_tool(&self, id: &str) -> Done {
        let urls = (self.world.env)("ALLTOOLS_TOOL_URLS").and_then(|t| serde_json::from_str::<Map<String, J>>(&t).ok()).filter(|u| !u.is_empty() && self.setup.view == "browser");
        let Some(urls) = urls else { return Ok(no(400, "not_browser", "ブラウザ版だけの操作です")) };
        let Some(tool) = self.catalog.by_id(id) else { return Ok(no(404, "no_tool", "そのツールはありません")) };
        if !self.rights.decide(&me(&self.world.env), &self.catalog).tabs.contains(&tool.id) {
            return Ok(no(403, "not_allowed", "この端末では、このツールのタブは出していません"));
        }
        ok(json!({"ok": true, "url": urls.get(id).cloned().unwrap_or_else(|| json!(""))}))
    }

    // --- 大設定 ---

    /// いまの管理者パスワード(決めていなければ `None`)
    fn stored(data: &settings::Values) -> Option<&str> {
        data.get(settings::ADMIN_PASSWORD).and_then(J::as_str).filter(|t| !strip(t).is_empty())
    }

    /// 設定を読めなければ断る(決めたパスワードがあるのに既定で通さない)
    fn verify(&self, password: &str) -> Result<bool, Stop> {
        Ok(admin_password::verify(password, Self::stored(&self.settings.checked()?), &self.world.first))
    }

    fn password_ok(&self, password: &str) -> Result<bool, Stop> {
        if password.is_empty() { Ok(false) } else { self.verify(password) }
    }

    fn need_admin(&self) -> Option<Answer> {
        (!self.session.open()).then(|| no(403, "locked", "管理者パスワードで鍵を開けてください"))
    }

    fn unlock(&self, body: &Body) -> Done {
        if body.get("lock").is_some_and(truthy) {
            self.session.set(false);
            return ok(json!({"ok": true, "admin": false}));
        }
        let right = self.verify(&text(body, "password"))?;
        self.session.set(right);
        if right { ok(json!({"ok": true, "admin": true})) } else { Ok(no(403, "bad_password", "パスワードが違います")) }
    }

    fn change_password(&self, body: &Body) -> Done {
        let (current, new) = (text(body, "current"), text(body, "new"));
        let refused = |reason: &str, message: &str| Ok(no(422, reason, message));
        if !self.verify(&current)? {
            return refused("wrong_password", "いまのパスワードが違います。");
        }
        if new.chars().count() < MIN_LENGTH {
            return refused("too_short", &format!("新しいパスワードは {MIN_LENGTH} 文字以上にしてください。"));
        }
        if new != text(body, "confirm") {
            return refused("mismatch", "確認のために入れたものと一致しません。");
        }
        if new == current {
            return refused("same", "いまと同じパスワードです。");
        }
        self.settings.update(settings::one(settings::ADMIN_PASSWORD, admin_password::encode(&new, &(self.world.salt)(), ITERATIONS)))?;
        ok(json!({"ok": true, "message": "管理者パスワードを変えました。"}))
    }

    fn change_theme(&self, body: &Body) -> Done {
        let theme = text(body, "theme");
        if !THEMES.contains(&theme.as_str()) {
            return Ok(no(400, "bad_value", "ライトかダークを選んでください"));
        }
        self.settings.update(settings::one(settings::THEME, theme.clone()))?;
        log::info(WEB, &format!("画面の色の既定を変えました: {theme}"));
        let label = if theme == "dark" { "ダーク" } else { "ライト" };
        ok(joined(json!({"ok": true, "theme": theme, "message": format!("画面の色の既定を{label}にしました(各ツールで自分で選んだ色はそのままです)")}), self.view()))
    }

    fn change_first_contact(&self, body: &Body) -> Done {
        let [low, high] = settings::FIRST_CONTACT_RANGE;
        let Some(minutes) = py_int(&trimmed(body, "minutes")).filter(|m| (low..=high).contains(m)) else {
            return Ok(no(400, "bad_value", &format!("{low}〜{high} の分(整数)で入れてください")));
        };
        self.settings.update(settings::one(settings::FIRST_CONTACT, minutes))?;
        log::info(WEB, &format!("最初の画面を待つ時間を変えました: {minutes} 分"));
        ok(joined(json!({"ok": true, "message": format!("ブラウザ版で画面が開かなかったとき、{minutes}分待って終わるようにしました(次に Start.vbs で開いたときから効きます)")}), self.view()))
    }

    /// ツールを、exe の処理か、前の処理(Python)で動かすか
    fn change_engine(&self, body: &Body) -> Done {
        if let Some(refused) = self.need_admin() {
            return Ok(refused);
        }
        let tool = self.catalog.all().find(|t| body.get("tool").is_some_and(|v| *v == t.id.as_str()) && RUST_TOOLS.iter().any(|r| r.0 == t.id));
        let Some((tool, python)) = tool.zip(body.get("python").and_then(J::as_bool)) else {
            return Ok(no(400, "bad_value", "ツールと、どちらの処理で動かすかを選んでください"));
        };
        let mut chosen: Vec<&str> = self.settings.python_tools().into_iter().filter(|t| *t != tool.id).collect();
        chosen.extend(python.then_some(tool.id.as_str()));
        self.settings.update(settings::one(settings::PYTHON_TOOLS, if chosen.is_empty() { J::Null } else { json!(chosen) }))?;
        log::info(WEB, &format!("処理の切り替え: {} を {} で動かします", tool.id, if python { "Python" } else { "exe" }));
        let label = if python { "前の処理(Python)" } else { "新しい処理(exe)" };
        ok(joined(json!({"ok": true, "message": format!("{}を{label}で動かします(日報複合ツールを次に開いたときから)", tool.title)}), self.view()))
    }

    fn change_location(&self, body: &Body) -> Done {
        if let Some(refused) = self.need_admin() {
            return Ok(refused);
        }
        let (folder, name) = (trimmed(body, "folder"), trimmed(body, "name"));
        if name.contains(['/', '\\']) {
            return Ok(no(400, "bad_value", "ファイル名にフォルダを入れないでください"));
        }
        let or_none = |t: &str| if t.is_empty() { J::Null } else { json!(t) };
        self.settings.update(Map::from_iter([(settings::SHARED_DIR.to_string(), or_none(&folder)), (settings::SHARED_NAME.into(), or_none(&name))]))?;
        let place = self.places.shown().path().display().to_string();
        log::info(WEB, &format!("共有の DB の置き場所を変えました: {place}"));
        let done = self.rights.sync(true)?;
        let what = if folder.is_empty() && name.is_empty() { "共有の DB の置き場所を既定に戻しました" } else { "共有の DB の置き場所を変えました" };
        let message = if done.error.is_empty() { format!("{what}: {place}") } else { format!("{what}。ただし、{}。場所が正しいか確かめてください", done.error) };
        ok(joined(json!({"ok": true, "message": message, "warn": !done.error.is_empty(), "sync": done.to_json()}), self.view()))
    }

    fn shipping(&self, work: impl FnOnce() -> Result<Outcome, Stop>) -> Done {
        if let Some(refused) = self.need_admin() {
            return Ok(refused);
        }
        let done = work()?;
        if !done.ok {
            return Ok(no(422, if done.reason.is_empty() { "failed" } else { &done.reason }, &done.message));
        }
        self.rights.sync_in_background();
        ok(joined(json!({"ok": true, "message": done.message}), self.view()))
    }

    // --- タブ表示権限 ---

    /// 共有の DB の場所。書く前の確かめ(鍵・設定・届くか)を済ませてから渡す
    fn writable(&self) -> Result<std::path::PathBuf, Answer> {
        if let Some(refused) = self.need_admin() {
            return Err(refused);
        }
        let path = self.places.path().map_err(|e| no(503, e.code, &e.text))?;
        if shared::reachable(&path) { Ok(path) } else { Err(no(422, "no_source", &format!("共有の DB に届きません: {}", path.display()))) }
    }

    fn write_rights(&self, work: impl FnOnce(&Path) -> Source<()>, done: &str) -> Done {
        let path = match self.writable() {
            Ok(path) => path,
            Err(refused) => return Ok(refused),
        };
        if let Err(e) = work(&path) {
            if !["stale_row", "no_row", "no_table"].contains(&e.code) {
                return Ok(no(422, e.code, &e.text));
            }
            self.rights.sync(true)?;
            return Ok(Answer::json(409, &joined(self.view(), json!({"ok": false, "error": {"code": e.code, "message": e.text}}))));
        }
        self.rights.sync(true)?;
        log::info(WEB, &format!("{done}({})", me(&self.world.env).label()));
        ok(joined(json!({"ok": true, "message": done}), self.view()))
    }

    /// 画面で入れた値を、表の行に。`before` は、直す前の「表示タブ」
    fn rights_row(&self, body: &Body, before: Option<&str>) -> Cells {
        let tabs = match body.get("tab_ids") {
            None => text(body, "tabs"),
            Some(ids) => {
                let ids: Vec<String> = ids.as_array().into_iter().flatten().map(py_str).filter(|t| self.catalog.by_id(t).is_some()).collect();
                before.map_or_else(|| rules::canonical(&ids, &self.catalog, true), |b| rules::edited(b, &ids, &self.catalog))
            }
        };
        let first = strip(&body.get("default_tab").map_or_else(String::new, text_or_empty)).to_string();
        let first = self.catalog.by_id(&first).or_else(|| self.catalog.find(&first)).map_or(first.clone(), |t| t.title.clone());
        let cells = [("ログインID", json!(trimmed(body, "login_id"))), ("PC名", json!(trimmed(body, "pc_name"))), ("表示タブ", json!(tabs)), ("既定タブ", json!(first)),
                     ("有効", json!(body.get("enabled").is_none_or(truthy))), ("備考", json!(trimmed(body, "note")))];
        cells.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    // --- 案内表示 ---

    fn press_notice(&self, body: &Body) -> Done {
        let worker = text(body, "worker").split(is_space).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        let due = self.guide.due()?;
        let same = due.notice.as_ref().is_some_and(|n| n.id == trimmed(body, "id")) && text(body, "report_date") == due.report_date && text(body, "shift") == due.shift;
        if !same {
            return Ok(no(409, "moved", "案内が変わりました。出し直します"));
        }
        if worker.is_empty() && due.notice.as_ref().is_some_and(|n| n.pick_worker) {
            return Ok(no(422, "no_worker", "押した人の名前を選んでください"));
        }
        let (shared, message) = self.guide.record(&due, &worker)?;
        ok(json!({"ok": true, "shared": shared, "message": message}))
    }

    fn notice_row(&self, body: &Body) -> Result<Cells, Answer> {
        let known = |k: &String| guide_rules::COLUMNS.iter().any(|(n, _)| n == k);
        let row: Cells = body.get("values").and_then(J::as_object).into_iter().flatten().filter(|(k, _)| known(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let bad = self.guide.check_values(&row);
        if bad.is_empty() { Ok(row) } else { Err(no(400, "bad_value", &bad)) }
    }

    /// `work` が文を返したら、`done` の代わりに画面へ出す
    fn write_notice(&self, work: impl FnOnce(&Path) -> Source<Option<String>>, done: &str) -> Done {
        let path = match self.writable() {
            Ok(path) => path,
            Err(refused) => return Ok(refused),
        };
        let told = match work(&path) {
            Ok(told) => told,
            Err(e) => {
                let status = if ["stale_row", "no_row"].contains(&e.code) { 409 } else { 422 };
                return Ok(Answer::json(status, &joined(json!({"ok": false, "error": {"code": e.code, "message": e.text}}), self.guide.view())));
            }
        };
        self.guide.reset();
        log::info(WEB, &format!("{done}({})", me(&self.world.env).label()));
        ok(joined(json!({"ok": true, "message": told.as_deref().unwrap_or(done)}), self.guide.view()))
    }

    fn change_line(&self, body: &Body) -> Done {
        if let Some(refused) = self.need_admin() {
            return Ok(refused);
        }
        let line = trimmed(body, "line");
        if !line.is_empty() && line_of(&line).is_empty() {
            return Ok(no(400, "bad_value", &format!("ライン名は {}(中板は 中板3 のように)のどれかで入れてください", guide_rules::LINE_NAMES.join("・"))));
        }
        self.settings.update(settings::one(KEY_LINE, if line.is_empty() { J::Null } else { json!(line) }))?;
        self.guide.reset();
        let message = format!("この端末のラインを {} にしました", if line.is_empty() { "(アクセス権限の表から)" } else { &line });
        ok(joined(json!({"ok": true, "message": message}), self.guide.view()))
    }

    // --- 管理者以外停止 ---

    fn stop_reply(&self, done: Result<String, Refused>) -> Done {
        let state = self.gate.state();
        let Refused { reason, message } = match done {
            Ok(message) => return ok(json!({"ok": true, "message": message, "state": state})),
            Err(refused) => refused,
        };
        let status = match reason {
            "wrong_password" | "not_administrator" => 403,
            "already_active" | "not_active" => 409,
            _ => 422,
        };
        Ok(Answer::json(status, &json!({"ok": false, "message": message, "state": state, "error": {"code": reason, "message": message}})))
    }

    /// 大設定の画面に出すもの全部
    fn view(&self) -> J {
        let who: Me = me(&self.world.env);
        let snap = self.rights.snapshot();
        let decision = self.rights.decide(&who, &self.catalog);
        let data = self.settings.load();
        let place = self.places.shown();
        let ((set_folder, set_name), (default_folder, default_name)) = (Places::configured(&data), self.places.fallback());
        let show = |p: &Path| p.display().to_string();
        let tools: Vec<J> = self.catalog.tools.iter().map(|t| {
            let local = t.local_root(&self.world.env);
            joined(t.to_json(), json!({"dir": show(&t.dir), "local": show(&local), "logs": show(&local.join("logs"))}))
        }).collect();
        let python = self.settings.python_tools();
        let engine = |t: &catalog::Tool| RUST_TOOLS.iter().find(|r| r.0 == t.id).map(|(id, what)| json!({"id": id, "title": t.title, "what": what, "python": python.contains(id)}));
        json!({
            "ok": true,
            "identity": who.to_json(),
            "theme_default": self.settings.theme(),
            "first_contact_min": self.settings.first_contact(),
            "first_contact_range": settings::first_contact_range(),
            "engines": self.catalog.all().filter_map(engine).collect::<J>(),
            "decision": decision.to_json(&self.catalog),
            "admin": self.session.peek(),
            "settings_error": self.settings.problem(),
            "password_custom": Self::stored(&data).is_some(),
            "source": {"folder": place.folder, "name": place.name, "path": show(&place.path()), "origin": place.origin, "default_folder": default_folder, "default_name": default_name,
                       "set_folder": set_folder, "set_name": set_name, "table": rules::TABLE, "state": snap.state, "imported_at": snap.imported_at, "checked_at": snap.checked_at,
                       "error": snap.error, "cached_from": snap.source},
            "rules": snap.rules.iter().map(|r: &Rule| r.to_json(&self.catalog)).collect::<J>(),
            "problems": rules::problems(&snap.rules, &self.catalog),
            "catalog": self.catalog.tools.iter().map(|t| t.to_json()).collect::<J>(),
            "tools": tools,
            "distribution": self.ship.summary(),
            "app": {"name": self.conf.text("display_name"), "version": self.conf.version(), "root": show(&self.setup.bundle), "local": show(&self.local), "logs": show(&self.local.join("logs"))},
        })
    }
}

fn no_key() -> Answer {
    no(400, "bad_value", "どの行かが分かりません")
}

fn no_condition(row: &Cells) -> Option<Answer> {
    (row["ログインID"] == "" && row["PC名"] == "").then(|| no(400, "bad_value", "ログインID か PC名 の少なくとも一方を入れてください(両方空の行は全員に効いてしまうので使えません)"))
}

/// 画面が見ていたタブ表示権限の行
fn seen_row(was: Option<&Body>) -> Cells {
    let names = [("login_id", "ログインID"), ("pc_name", "PC名"), ("tabs", "表示タブ"), ("default_tab", "既定タブ"), ("enabled", "有効"), ("note", "備考")];
    names.iter().filter_map(|(key, column)| was?.get(*key).map(|v| (column.to_string(), if *key == "enabled" { json!(truthy(v) as i64) } else { v.clone() }))).collect()
}

/// 画面が見ていた案内表示の行
fn given_row(body: &Body) -> Cells {
    body.get("was").and_then(J::as_object).cloned().unwrap_or_default()
}
