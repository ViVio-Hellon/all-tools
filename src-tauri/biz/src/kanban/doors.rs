//! 看板の画面の道。断る順・記録の残し方・答えの形は、Flask のときと同じ。元: `app/__init__.py` `app/shell.py` `app/routes/`

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local as Clock;
use percent_encoding::percent_decode_str;
use serde_json::{json, Map, Value as J};
use sha1::{Digest, Sha1};

use super::board::{err, mode_name, truthy};
use super::conf::{Conf, Trouble};
use super::desk::{Desk, SITE, VIEW, WAREHOUSE};
use super::diary::{args_of, new_ref, request, Entry, KEEP_DAYS};
use super::front::{held, Kanban};
use super::lines::display_name;
use super::report::Kind;
use super::screens::Beat;
use super::{closed_day, dist, refresh, report_page, text};
use crate::http::{self, same, Answer, Ask};
use crate::log::{self, Level};
use crate::pyjson::{ascii_only, dumps, py_str};
use crate::pynum::{digit, strip};
use crate::pypath::join;
use crate::pystr::head;
use crate::save_out::{self, SaveOut};
use crate::templates::{html_escape, quote, Pages};
use crate::ui_memory;

const APP: &str = "kanban.app";
const HEALTH: &str = "kanban.app.routes.health";
const SETTINGS: &str = "kanban.app.routes.settings";
const TRACE: &str = "kanban.app.routes.trace";
/// 看板は、入れ替えの Access をそのまま受け取る
const MAX_BODY: usize = 512 * 1024 * 1024;
const FRAME: &str = "frame-ancestors 'self' http://127.0.0.1:* http://localhost:*";
const CLIENT_PER_MINUTE: usize = 20;
const ALIVE_MS: u64 = 5_000;
/// 「終了します」の答えが画面に届いてから閉じる
const SHUTDOWN_DELAY: Duration = Duration::from_millis(300);
/// 記録しない道(数秒ごとに来る・記録そのものの口)
const UNTRACED: [&str; 4] = ["/api/alive", "/api/health", "/api/client-log", "/api/trace"];
/// 持ち主でない画面からでも通す
const ANY_SCREEN: [&str; 4] = ["/api/health", "/api/alive", "/api/shutdown", "/api/client-log"];
/// 書く順番を待たせない
const NO_WAIT: [&str; 5] = ["/api/health", "/api/alive", "/api/shutdown", "/api/mode", "/api/client-log"];
/// 待機画面の段
const STAGES: [(&str, &str); 4] = [("env", "実行環境を確認中"), ("prepare", "アプリを準備中"), ("connect", "接続を確認中"), ("done", "起動完了")];

type Done = Result<Answer, String>;

/// 道の行き先
#[derive(Clone, Copy)]
enum Way {
    Board(&'static str),
    Settings(&'static str),
    Here(fn(&Kanban, &Arc<Desk>, &Ask) -> Done),
}
use Way::{Board, Here, Settings};

const WAYS: &[(&str, &str, Way)] = &[
    ("GET", "/", Here(Kanban::home)),
    ("GET", "/board", Here(Kanban::board_page)),
    ("GET", "/settings", Here(Kanban::settings_page)),
    ("GET", "/api/health", Here(Kanban::health)),
    ("POST", "/api/alive", Here(Kanban::alive)),
    ("POST", "/api/shutdown", Here(Kanban::shutdown)),
    ("POST", "/api/save-out", Here(Kanban::save_out)),
    ("POST", "/api/save-out/folders", Here(Kanban::save_out)),
    ("POST", "/api/save-out/open", Here(Kanban::save_out)),
    // 盤
    ("GET", "/api/board", Board("board")),
    ("GET", "/api/status", Here(Kanban::status)),
    ("POST", "/api/refresh", Board("refresh")),
    ("POST", "/api/board/order", Board("order")),
    ("POST", "/api/board/ship", Board("ship")),
    ("POST", "/api/board/hold", Board("hold")),
    ("POST", "/api/board/acknowledge", Board("acknowledge")),
    ("POST", "/api/board/batch-reset", Board("batch_reset")),
    ("POST", "/api/board/batch-ship", Board("batch_ship")),
    ("GET", "/api/comments", Board("comments")),
    ("POST", "/api/comments", Board("post_comment")),
    ("POST", "/api/dropped/clear", Board("clear_dropped")),
    // 帳票
    ("GET", "/api/report/available", Here(Kanban::reports)),
    // 記録
    ("POST", "/api/client-log", Here(Kanban::client_log)),
    ("GET", "/api/trace", Here(Kanban::traces)),
    ("GET", "/api/trace/item", Here(Kanban::traces)),
    ("GET", "/api/trace/csv", Here(Kanban::traces)),
    ("GET", "/api/log-dir", Here(Kanban::log_dir)),
    ("POST", "/api/log-dir", Here(Kanban::set_log_dir)),
    // 集計
    ("GET", "/api/stats", Here(Kanban::stats)),
    ("GET", "/api/stats/csv", Here(Kanban::stats_csv)),
    ("POST", "/api/stats/csv/save", Here(Kanban::stats_csv_save)),
    ("POST", "/api/stats/mistake-minutes", Settings("set_mistake_minutes")),
    // 設定
    ("GET", "/api/settings", Settings("state")),
    ("POST", "/api/table-refresh/upload", Here(Kanban::upload)),
    ("POST", "/api/table-refresh/plan", Settings("table_refresh_plan")),
    ("POST", "/api/table-refresh/run", Settings("table_refresh_run")),
    ("POST", "/api/distribution/export", Settings("distribution_export")),
    ("POST", "/api/distribution/reapply", Settings("distribution_reapply")),
    ("POST", "/api/distribution/remove", Settings("distribution_remove")),
    ("POST", "/api/distribution/build", Here(Kanban::make_dist)),
    ("POST", "/api/behavior", Settings("save_behavior")),
    ("GET", "/api/admin/state", Settings("admin_state")),
    ("POST", "/api/admin/unlock", Settings("admin_unlock")),
    ("POST", "/api/admin/lock", Settings("admin_lock_now")),
    ("POST", "/api/admin/verify", Settings("verify")),
    ("POST", "/api/admin/password", Settings("change_password")),
    ("POST", "/api/mode", Settings("set_mode")),
    ("POST", "/api/view-site", Settings("set_view_site")),
    ("GET", "/api/access", Settings("access_state")),
    ("POST", "/api/access-db-path", Settings("set_access_db_path")),
    ("GET", "/api/history-db-status", Settings("history_db_status")),
    ("POST", "/api/history-db-path", Settings("set_history_db_path")),
    ("POST", "/api/csv-dir", Settings("set_csv_dir")),
    ("POST", "/api/line", Settings("set_line")),
    ("POST", "/api/shared-db-path", Settings("set_shared_db_path")),
    ("GET", "/api/shared-db-status", Settings("shared_db_status")),
    ("GET", "/api/file-places", Settings("file_places")),
    ("POST", "/api/sync/discard-failed", Settings("discard_failed")),
    ("POST", "/api/sync/retry-failed", Settings("retry_failed")),
    ("POST", "/api/reimport", Settings("reimport")),
    ("POST", "/api/fs/list", Settings("fs_list")),
    ("GET", "/api/master", Settings("master_frame")),
    ("GET", "/api/master/table", Settings("master_table")),
    ("POST", "/api/master/update", Settings("master_update")),
    ("POST", "/api/master/insert", Settings("master_insert")),
    ("POST", "/api/master/delete", Settings("master_delete")),
];

/// 型紙・部品の印・画面ごとの小さな覚え
pub(super) struct Doors {
    pages: Pages,
    boot: Option<String>,
    import_map: J,
    save: SaveOut,
    /// 書く要求は1つずつ通す
    writing: Mutex<()>,
    told: Mutex<VecDeque<Instant>>,
    noted: AtomicBool,
}

impl Doors {
    pub fn new(tool: &Path) -> Self {
        let app = tool.join("app");
        let (stamp, imports) = stamped(&app.join("static"));
        Self {
            pages: Pages::new(&app.join("templates"), &stamp).ascii(), boot: std::fs::read_to_string(app.join("templates").join("boot_screen.html")).ok(),
            import_map: json!({"imports": imports}), save: SaveOut::default(), writing: Mutex::default(), told: Mutex::default(), noted: AtomicBool::new(false),
        }
    }
}

/// 部品一式の中身の印と、JS どうしの読み込みを印付きの宛先へ振り替える表
fn stamped(folder: &Path) -> (String, Map<String, J>) {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()) {
            if p.is_dir() { walk(&p, out) } else { out.push(p) }
        }
    }
    let mut files = Vec::new();
    walk(folder, &mut files);
    files.sort();
    let mut digest = Sha1::new();
    let names: Vec<String> = files.iter().map(|p| {
        let name = p.strip_prefix(folder).unwrap_or(p).components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        digest.update(&name);
        digest.update(std::fs::read(p).unwrap_or_else(|_| b"?".to_vec()));
        name
    }).collect();
    let stamp: String = digest.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()[..12].into();
    let imports = names.iter().filter(|n| n.starts_with("js/") && n.ends_with(".js")).map(|n| (format!("/static/{n}"), format!("/static/{n}?v={stamp}").into())).collect();
    (stamp, imports)
}

fn say(status: u16, v: &J) -> Answer {
    Answer::json_ascii(status, v)
}
fn refuse(status: u16, code: &str, message: &str) -> Answer {
    say(status, &err(code, message, ""))
}
/// 画面を届けた足跡
fn footprint(ask: &Ask, a: &Answer) {
    if ask.method == "GET" && !ask.path.starts_with("/api/") && !ask.path.starts_with("/static/") {
        log::info("kanban.bridge", &format!("画面 GET {} → {}", ask.path, a.status));
    }
}
/// `{status, body}` の答え
fn reply(done: &J) -> Answer {
    say(done["status"].as_u64().unwrap_or(500) as u16, &done["body"])
}
fn changes(ask: &Ask) -> bool {
    !["GET", "HEAD", "OPTIONS"].contains(&ask.method.as_str())
}
fn get_json(ask: &Ask) -> J {
    ask.json(false).unwrap_or(J::Null)
}
fn csv_file(ascii: &str, name: &str, content: &str) -> Answer {
    let mut a = Answer::new(200, "text/csv; charset=utf-8", format!("\u{feff}{content}"));
    a.set("Content-Disposition", format!("attachment; filename={ascii}; filename*=UTF-8''{}", quote(name, b"_.-~/")));
    a
}

impl Kanban {
    pub(super) fn reply(&self, ask: &Ask) -> Answer {
        if ask.body.len() > MAX_BODY {
            return http::too_large(512);
        }
        if !self.is_built() {
            return log::with(self.diary.sink(None), || {
                let a = self.waiting(ask);
                footprint(ask, &a);
                a
            });
        }
        let (number, from) = (new_ref("R"), Instant::now());
        let asked = request(ask, &number);
        let mut a = log::with(self.diary.sink(Some(asked.clone())), || {
            let done = catch_unwind(AssertUnwindSafe(|| self.pass(ask))).unwrap_or_else(|_| Err("思わぬ失敗".into()));
            let mut a = done.unwrap_or_else(|why| self.failed(ask, &number, &why));
            self.note(ask, &asked, &number, &mut a, from.elapsed());
            footprint(ask, &a);
            a
        });
        a.set("X-Content-Type-Options", "nosniff");
        a.set("Content-Security-Policy", FRAME);
        a.set("Referrer-Policy", "no-referrer");
        a.set("Cache-Control", if ask.path.starts_with("/static/") { "no-cache" } else { "no-store" });
        if !ask.path.starts_with("/static/") {
            a.set("Pragma", "no-cache");
            a.set("Expires", "0");
        }
        if ask.method == "HEAD" {
            a.body.clear();
        }
        a
    }

    // ---------------------------------------------------------------- 本体ができるまで
    fn waiting(&self, ask: &Ask) -> Answer {
        let raw = |status: u16, v: J| {
            let mut a = Answer::new(status, "application/json; charset=utf-8", dumps(&v));
            a.set("Cache-Control", "no-store");
            a
        };
        match ask.path.as_str() {
            "/api/health" => {
                let s = held(&self.stage);
                raw(200, json!({
                    "app_id": self.conf.text("app_id"), "display_name": self.conf.text("display_name"), "version": self.conf.version(), "mode": self.mode(), "port": 0, "pid": std::process::id(),
                    "ready": false, "stage": s.text, "stage_key": s.key, "startup_error": s.error, "uptime_sec": 0.0, "job": null}))
            }
            "/" | "" => {
                let mut a = Answer::html(self.boot_page());
                a.set("Cache-Control", "no-store");
                a
            }
            "/api/shutdown" => {
                if ask.method != "POST" || !self.token_ok(ask) {
                    return raw(403, json!({"stopped": false, "error": {"code": "forbidden", "message": "起動トークンが違います"}}));
                }
                if ask.json(true).is_some_and(|b| truthy(&b["check"])) {
                    return raw(200, json!({"stopped": false, "can_stop": true}));
                }
                log::info("kanban.boot_server", "待機画面で停止要求を受け付けました(本体はまだ/組み立てに失敗)");
                self.stop_soon();
                raw(200, json!({"stopped": true, "message": "終了します"}))
            }
            _ => raw(503, json!({"error": {"code": "starting", "message": "起動しています。しばらくお待ちください。"}})),
        }
    }

    fn boot_page(&self) -> String {
        let js = |v: J| ascii_only(&dumps(&v));
        let choice = self.memory.values().get("kanban.theme_choice").map(py_str).filter(|c| ["light", "dark", "auto"].contains(&c.as_str())).unwrap_or_default();
        let items = STAGES.map(|(key, label)| format!("    <li data-key=\"{key}\" data-state=\"\"><span class=\"dot\"></span>{label}</li>")).join("\n");
        let values = [
            ("display_name", html_escape(&self.conf.text("display_name"))), ("version_label", html_escape(&self.conf.version_label())), ("stage_items", items), ("token_js", js(self.setup.token.as_str().into())),
            ("app_id_js", js(self.conf.text("app_id").into())), ("home_js", js("/".into())), ("poll_ms", self.conf.int("monitoring.job_poll_ms").to_string()), ("choice_js", js(choice.into())),
            ("order_js", js(STAGES.map(|(k, _)| k).to_vec().into())),
        ];
        let Some(page) = &self.doors.boot else { return format!("<!doctype html><meta charset=\"utf-8\"><title>{}</title><p>起動しています。</p>", values[0].1) };
        // Python の `str.format` と同じ読み方(`{{` `}}` は括弧そのもの)
        let (mut out, mut rest) = (String::with_capacity(page.len()), page.as_str());
        while let Some(at) = rest.find(['{', '}']) {
            out += &rest[..at];
            let here = &rest[at..];
            rest = if here.starts_with("{{") || here.starts_with("}}") {
                out += &here[..1];
                &here[2..]
            } else if let Some((name, after)) = here[1..].split_once('}') {
                out += values.iter().find(|(k, _)| *k == name).map_or("", |(_, v)| v);
                after
            } else {
                ""
            };
        }
        out + rest
    }

    // ---------------------------------------------------------------- 断る順
    fn mode(&self) -> &str {
        self.opened.get().map_or(SITE, |o| &o.mode)
    }
    fn token_ok(&self, ask: &Ask) -> bool {
        same(Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).unwrap_or(ask.arg("t").unwrap_or("")), &self.setup.token)
    }

    /// 守り。断るときはその答え
    fn guarded(&self, ask: &Ask) -> Option<Answer> {
        let (path, host) = (ask.path.as_str(), ask.head("host"));
        if !["127.0.0.1", "localhost", "app.localhost"].contains(&host.split(':').next().unwrap_or("")) {
            log::warn(APP, &format!("Host不一致で拒否: {host}"));
            return Some(refuse(400, "bad_host", "このアドレスからは利用できません"));
        }
        if !path.starts_with("/api/") && !path.starts_with("/report/") {
            return None;
        }
        let site = ask.head("sec-fetch-site");
        if !["", "same-origin", "none"].contains(&site) {
            log::warn(APP, &format!("別オリジンからの要求を拒否: {site} {path}"));
            return Some(refuse(403, "cross_origin", "別のページからは利用できません"));
        }
        if path != "/api/health" && path != "/api/alive" && !self.token_ok(ask) {
            log::warn(APP, &format!("トークン不一致で拒否: {path}"));
            return Some(refuse(401, "bad_token", "この画面は無効になりました。アプリを開き直してください"));
        }
        None
    }

    /// 持ち主でない画面からの「変える操作」を断る
    fn other_screen(&self, ask: &Ask) -> Option<Answer> {
        let id = ask.head("x-screen");
        if !changes(ask) || !ask.path.starts_with("/api/") || ANY_SCREEN.contains(&ask.path.as_str()) || id.is_empty() || self.screens.is_holder(id) {
            return None;
        }
        let prior = ask.head("x-screen-prior");
        if !prior.is_empty() {
            // 読み込み直した直後の操作が、最初の心拍より先に届いた
            self.screens.beat(id, Beat { hidden: false, replaces: "", reloads: prior });
            if self.screens.is_holder(id) {
                return None;
            }
        }
        log::info(APP, &format!("持ち主でない画面からの操作を断りました: {}", ask.path));
        Some(refuse(423, "not_active", "この画面では操作できません。このアプリは別のタブで開いています。"))
    }

    fn pass(&self, ask: &Ask) -> Done {
        if let Some(no) = self.guarded(ask) {
            return Ok(no);
        }
        if ask.path == ui_memory::PATH {
            let (status, v) = ui_memory::respond(&self.memory, ask);
            return Ok(say(status, &v));
        }
        if let Some(no) = self.other_screen(ask) {
            return Ok(no);
        }
        let _one = (changes(ask) && !NO_WAIT.iter().any(|p| ask.path.starts_with(p))).then(|| held(&self.doors.writing));
        self.route(ask)
    }

    fn route(&self, ask: &Ask) -> Done {
        let (path, method) = (ask.path.as_str(), if ask.method == "HEAD" { "GET" } else { &ask.method });
        let report = path.strip_prefix("/report/").filter(|k| !k.is_empty() && !k.contains('/'));
        let mut methods: Vec<&str> = WAYS.iter().filter(|(_, p, _)| *p == path).map(|(m, _, _)| *m).collect();
        if report.is_some() {
            methods.push("GET");
        }
        if methods.is_empty() {
            return Ok(refuse(404, "not_found", if path.starts_with("/api/") { "その操作はこのモードでは使えません" } else { "ページが見つかりません" }));
        }
        if !methods.contains(&method) {
            let mut a = if method == "OPTIONS" { Answer::new(200, "text/html; charset=utf-8", "") } else { http::not_allowed() };
            let heads = if methods.contains(&"GET") { vec!["HEAD"] } else { vec![] };
            a.set("Allow", [methods, heads, vec!["OPTIONS"]].concat().join(", "));
            return Ok(a);
        }
        let desk = self.desk().ok_or("手元のDBの用意がまだです")?;
        if let Some(kind) = report {
            return self.report(&desk, ask, kind);
        }
        match WAYS.iter().find(|(m, p, _)| *m == method && *p == path).map(|(_, _, way)| *way) {
            Some(Board(name)) => Ok(reply(&self.board(&desk, name, ask)?)),
            Some(Settings(name)) => Ok(reply(&self.settings(&desk, name, ask, &get_json(ask))?)),
            Some(Here(work)) => work(self, &desk, ask),
            None => Ok(http::not_found()),
        }
    }

    fn board(&self, desk: &Arc<Desk>, name: &str, ask: &Ask) -> Result<J, String> {
        desk.ask("board", &json!({"route": name, "args": args_of(ask), "body": get_json(ask)}))
    }
    /// 設定画面の仕事。担当ラインが変わっていれば、記録に添える場面も替える
    fn settings(&self, desk: &Arc<Desk>, name: &str, ask: &Ask, body: &J) -> Result<J, String> {
        let (before, done) = (desk.scene(), desk.ask("settings", &json!({"route": name, "args": args_of(ask), "body": body, "at": format!("{} {}", ask.method, ask.path)}))?);
        let now = desk.scene();
        if now != before {
            self.diary.set_scene(self.mode(), &now.0);
        }
        Ok(done)
    }
    /// 管理者パスワードの確かめ。断るときはその答え
    fn admin(&self, desk: &Arc<Desk>, ask: &Ask, body: &J) -> Result<Option<Answer>, String> {
        let done = self.settings(desk, "check", ask, body)?;
        Ok((done["status"] != 200).then(|| reply(&done)))
    }

    // ---------------------------------------------------------------- 画面
    fn home(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        Ok(http::redirect(&match ask.arg("t").unwrap_or("") {
            "" => "/board".to_string(),
            token => format!("/board?t={token}"),
        }))
    }

    /// 画面の外枠に渡す値
    fn shell(&self, desk: &Arc<Desk>, active: &str) -> J {
        let (mode, (line, helps)) = (self.mode(), desk.scene());
        let (view, health) = (mode == VIEW, self.conf.int("monitoring.health_poll_seconds") * 1000);
        let view_site = view && helps;
        let (note, tone, color, mark) = match mode {
            WAREHOUSE => ("発送する・注文中にする", "warehouse", "#2e9e51", "倉"),
            VIEW => (if view_site { "状況を見る・担当ラインの発注" } else { "発注/発送の状況を見る" }, "view", "#8a949e", "見"),
            _ => ("発注する・届いた資材を確認する", "site", "#d94040", "現"),
        };
        let item = |key: &str, label: &str, note: &str| json!({"key": key, "label": label, "url": format!("/{key}"), "note": note, "badge": "", "badge_kind": "todo"});
        json!({
            "active": active, "nav": [item("board", "看板", note), item("settings", "設定", "接続先とモード")], "mode": mode,
            "mode_label": if view_site { format!("倉庫参照(担当: {})", if line.is_empty() { "未設定" } else { display_name(&line) }) } else { mode_name(mode).into() },
            "mode_tone": tone, "read_only": view, "desktop": self.setup.view != "browser", "hosted": true,
            "line_label": if !line.is_empty() && (mode == SITE || view_site) { display_name(&line) } else { "" }, "line": line,
            "display_name": self.conf.text("display_name"), "version_label": self.conf.version_label(),
            "favicon": format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" rx=\"6\" fill=\"{color}\"/><text x=\"16\" y=\"23\" font-size=\"19\" font-family=\"sans-serif\" text-anchor=\"middle\" fill=\"#ffffff\">{mark}</text></svg>"),
            "startup_notice": self.opened.get().map_or("", |o| &o.notice), "token": self.setup.token, "health_poll_ms": health, "board_poll_ms": (health / 3).max(2000), "alive_poll_ms": ALIVE_MS,
            "import_map": self.doors.import_map})
    }
    fn page(&self, name: &str, mut values: J, more: J) -> Done {
        if let (Some(all), J::Object(more)) = (values.as_object_mut(), more) {
            all.extend(more);
        }
        let tag = self.memory.tag(&self.setup.token, ui_memory::shell_theme(&self.setup.alltools_settings));
        self.doors.pages.render(name, &values, &[("ui_memory_tag", tag)]).map(Answer::html)
    }

    fn board_page(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let mut body = self.board(desk, "page", ask)?["body"].take();
        // 現場と倉庫の両方を使える端末だけ、画面から行き来できる
        let both = desk.grant().is_some_and(|g| g.allows(SITE) && g.allows(WAREHOUSE));
        body["switch_modes"] = [SITE, WAREHOUSE].iter().filter(|m| both && **m != self.mode()).map(|m| json!({"key": m, "label": mode_name(m)})).collect();
        body["closed_day"] = closed_day::notice(Clock::now().date_naive()).into();
        self.page("board.html", self.shell(desk, "board"), body)
    }
    fn settings_page(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let state = self.settings(desk, "state", ask, &J::Null)?["body"].take();
        self.page("settings.html", self.shell(desk, "settings"), json!({"state": state}))
    }
    fn status(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let mut done = self.board(desk, "status", ask)?;
        done["body"]["closed_day"] = closed_day::notice(Clock::now().date_naive()).into();
        Ok(reply(&done))
    }

    // ---------------------------------------------------------------- 起動の確かめ・心拍・停止
    fn health(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let (remote, busy) = (self.remote.from_query(|name| ask.arg(name).map(String::from)), self.busy());
        let s = held(&self.stage);
        Ok(say(200, &json!({
            "app_id": self.conf.text("app_id"), "display_name": self.conf.text("display_name"), "version": self.conf.version(), "mode": self.mode(), "line": desk.scene().0, "port": 0,
            "pid": std::process::id(), "ready": s.ready, "stage": s.text, "stage_key": s.key, "startup_error": s.error,
            "uptime_sec": (self.began.elapsed().as_secs_f64() * 10.0).round() / 10.0, "busy": busy, "remote_stop": remote})))
    }

    fn alive(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        let (arg, on) = (|k: &str| ask.arg(k).unwrap_or(""), |k: &str| ask.arg(k) == Some("1"));
        if self.setup.view != "browser" && !self.doors.noted.swap(true, Ordering::SeqCst) {
            if on("desktop") {
                log::info(HEALTH, "デスクトップ版の窓から画面がつながりました(外枠の機能を使えます)");
            } else {
                log::warn(HEALTH, "デスクトップ版なのに、画面から外枠の機能が見えません(帳票の窓・保存ダイアログ・モードの切り替えが動きません)");
            }
        }
        let id = arg("screen");
        if on("leaving") {
            self.screens.leave(id);
            return Ok(say(200, &json!({"ok": true, "watching": false})));
        }
        let claim = if on("take") {
            log::info(HEALTH, &format!("画面の持ち主が移りました: {}", if id.is_empty() { "(名乗りなし)" } else { id }));
            self.screens.take_over(id)
        } else {
            self.screens.beat(id, Beat { hidden: on("hidden"), replaces: arg("replaces"), reloads: arg("reloads") })
        };
        Ok(say(200, &json!({"ok": true, "watching": false, "active": claim.active, "others": claim.others, "held_sec": claim.held_sec})))
    }

    fn stop_soon(&self) {
        if let Some(me) = held(&self.me).upgrade() {
            std::thread::spawn(move || {
                std::thread::sleep(SHUTDOWN_DELAY);
                me.stop();
            });
        }
    }
    /// 送っていない操作があれば断る。`force` なら、承知のうえで止める
    fn shutdown(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        let (body, reason) = (get_json(ask), self.busy());
        let force = truthy(&body["force"]);
        if !reason.is_empty() && !force {
            log::info(HEALTH, &format!("処理中のため停止しません: {reason}"));
            return Ok(say(409, &json!({"stopped": false, "reason": "busy", "running": [reason], "message": reason, "busy": reason, "error": {"code": "busy", "message": reason}})));
        }
        if truthy(&body["check"]) {
            let failed = if force { self.remote.keep_for_force() } else { String::new() };
            return Ok(if failed.is_empty() {
                say(200, &json!({"stopped": false, "can_stop": true}))
            } else {
                say(409, &json!({"stopped": false, "reason": "keep_failed", "running": [failed], "message": failed}))
            });
        }
        log::info(HEALTH, &format!("停止要求を受け付けました (force={})", py_str(&force.into())));
        self.stop_soon();
        Ok(say(200, &json!({"stopped": true, "forced": force})))
    }

    // ---------------------------------------------------------------- フォルダーへ書く
    fn conf_now(&self) -> Conf<'_> {
        Conf::load(&self.facts)
    }
    fn save_out(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        let usual = || {
            let conf = self.conf_now();
            Ok((PathBuf::from(conf.csv_dir()), strip(&conf.text("csv_dir")).is_empty()))
        };
        let (status, v) = save_out::respond(&self.doors.save, ask, &usual, APP)?;
        Ok(say(status, &v))
    }

    // ---------------------------------------------------------------- 帳票
    fn reports(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let Some((line, mode)) = desk.line_to_print(ask.arg("line").unwrap_or(""), true)? else {
            return Ok(say(200, &json!({"line": "", "reports": []})));
        };
        Ok(reply(&report_page(None, &line, &mode, &desk.store.items(&line)?, false, Clock::now().naive_local())))
    }
    fn report(&self, desk: &Arc<Desk>, ask: &Ask, kind: &str) -> Done {
        let no = || Ok(refuse(404, "not_found", "ページが見つかりません"));
        if !Kind::find(kind).is_some() {
            return no();
        }
        let Some((line, mode)) = desk.line_to_print(ask.arg("line").unwrap_or(""), false)? else { return no() };
        let auto = self.conf_now().get("auto_print") == true;
        let done = report_page(Some(kind), &line, &mode, &desk.store.items(&line)?, auto, Clock::now().naive_local());
        if done["status"] != 200 {
            log::info("kanban.app.routes.report", &format!("このモードでは出せない帳票です: {kind} ({mode})"));
            return no();
        }
        log::info("kanban.app.routes.report", &format!("帳票を作りました: {kind} line={line} 明細={}", done["count"]));
        Ok(Answer::new(200, "text/html; charset=utf-8; charset=utf-8", text(&done, "text"))) // 字の種類が2つ並ぶのは、これまでのまま
    }

    // ---------------------------------------------------------------- 集計
    fn stats_work(&self, desk: &Arc<Desk>, what: &str, args: J) -> Result<J, String> {
        let conf = self.conf_now();
        // 写し直しの世代は、同じ exe の中で数えている(ここからは進めない)
        super::stats_of(what, &args, conf.number("mistake_minutes") as i64, &desk.shared(), &desk.history(), Clock::now().naive_local())
    }
    fn stats(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let mut done = self.stats_work(desk, "stats", args_of(ask))?;
        done["body"]["csv_dir"] = self.conf_now().csv_dir().into();
        Ok(reply(&done))
    }
    fn stats_csv(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let done = self.stats_work(desk, "stats_csv", args_of(ask))?;
        Ok(if done["status"] == 200 { csv_file("kanban_stats.csv", &text(&done, "name"), &text(&done, "text")) } else { reply(&done) })
    }
    fn stats_csv_save(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let done = self.stats_work(desk, "stats_csv", ask.fields().into())?;
        if done["status"] != 200 {
            return Ok(reply(&done));
        }
        let (conf, name) = (self.conf_now(), text(&done, "name"));
        let folder = conf.csv_dir();
        let content = format!("\u{feff}{}", text(&done, "text")).into_bytes();
        Ok(match self.doors.save.save(Path::new(&folder), &name, content, strip(&conf.text("csv_dir")).is_empty()) {
            Err(no) => refuse(no.status, no.code, &format!("CSV を書けませんでした。{}", no.message)),
            Ok(path) => {
                let said = format!("CSV を書き出しました: {}", path.display());
                log::info(SETTINGS, &said);
                say(200, &json!({"ok": true, "path": path.display().to_string(), "folder": folder, "message": said}))
            }
        })
    }

    // ---------------------------------------------------------------- 表の入れ替え・配布用フォルダ
    /// 落とされたファイルを、そのままのバイト列で受け取り、中を見る
    fn upload(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let form = ask.form();
        let part = |key: &str| form.iter().find(|p| p.name == key);
        let word = |key: &str| part(key).map_or_else(String::new, |p| String::from_utf8_lossy(p.content).into_owned());
        let dropped = part("file").filter(|p| !p.filename.is_empty());
        let password = match dropped {
            Some(_) => word("password"),
            None => percent_decode_str(ask.head("x-admin-password")).decode_utf8_lossy().into_owned(),
        };
        if let Some(no) = self.admin(desk, ask, &json!({"password": password}))? {
            return Ok(no);
        }
        let given = |key: &str| ask.arg(key).unwrap_or("").to_string();
        let (name, size, content) = match dropped {
            Some(p) => (p.filename.clone(), word("size"), p.content),
            None => (given("name"), given("size"), ask.body.as_slice()),
        };
        if name.is_empty() {
            return Ok(refuse(400, "no_file", "ファイルを落としてください"));
        }
        let expected = (!size.is_empty() && size.chars().all(|c| digit(c).is_some())).then(|| crate::pynum::py_int(&size)).flatten();
        let saved = match refresh::save_upload(&name, content, &Path::new(&self.facts.local_dir("work")).join("中身を入れ替える"), expected) {
            Ok(path) => path.display().to_string(),
            Err(why) => return Ok(refuse(400, "bad_file", &why)),
        };
        let plan = self.settings(desk, "plan", ask, &json!({"path": saved}))?["body"].take();
        Ok(say(200, &json!({"path": saved, "plan": plan})))
    }

    fn make_dist(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let body = get_json(ask);
        if let Some(no) = self.admin(desk, ask, &body)? {
            return Ok(no);
        }
        let with = body.get("with_settings").is_none_or(truthy);
        Ok(match dist::build(&self.facts, &self.setup.dir, &self.conf.version(), with, Clock::now().naive_local()) {
            Err(dist::Refused::No(why)) => refuse(400, "build_failed", &why),
            Err(dist::Refused::Io(why)) => refuse(500, "build_failed", &format!("配布用フォルダを作れませんでした: {why}")),
            Ok((out, lines)) => {
                let said = format!("配布用フォルダを作りました: {}", out.display());
                log::info(SETTINGS, &said);
                say(200, &json!({"ok": true, "path": out.display().to_string(), "lines": lines, "message": said}))
            }
        })
    }

    // ---------------------------------------------------------------- 記録
    /// 画面の中で起きたエラーを記録に残す
    fn client_log(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        {
            let (mut told, now) = (held(&self.doors.told), Instant::now());
            told.retain(|at| now.duration_since(*at) < Duration::from_secs(60));
            if told.len() >= CLIENT_PER_MINUTE {
                return Ok(say(200, &json!({"ok": false, "dropped": true})));
            }
            told.push_back(now);
        }
        let body = get_json(ask);
        let part = |key: &str, limit: usize| body.get(key).filter(|v| truthy(v)).map_or_else(String::new, |v| head(&py_str(v), limit).to_string());
        let or = |t: String, other: &str| if t.is_empty() { other.to_string() } else { t };
        let number = self.diary.record(Entry {
            kind: "client", what: &or(part("message", 1000), "(文なし)"), level: Some(Level::Error), place: &format!("画面 {}", part("page", 200)),
            exception: json!({"chain": [{"type": or(part("type", 100), "Error"), "message": part("message", 1000), "at": format!("{}:{}:{}", part("source", 300), part("line", 10), part("col", 10))}], "traceback": part("stack", 6000)}),
            extra: json!({"user_agent": head(ask.head("user-agent"), 200), "action": part("action", 300)}), ..Entry::default()
        });
        log::info(TRACE, &format!("画面でエラー: {} ({number})", part("message", 300)));
        Ok(say(200, &json!({"ok": true, "ref": number})))
    }

    fn traces(&self, _: &Arc<Desk>, ask: &Ask) -> Done {
        let (root, legacy) = match self.diary.records() {
            Some(root) => (root.clone(), root.parent().and_then(Path::parent).map(|dir| dir.join("KanbanSystem").join("記録"))),
            None => (records_of(&self.conf_now().log_dir(), "kanban").into(), None),
        };
        let reads: Vec<PathBuf> = [Some(root.clone()), legacy].into_iter().flatten().collect();
        let what = match ask.path.as_str() {
            "/api/trace/item" => "trace_item",
            "/api/trace/csv" => "trace_csv",
            _ => "trace",
        };
        let done = super::ask(what, &json!({"args": args_of(ask), "root": root, "reads": reads, "me": self.facts.me.pc}), Clock::now().naive_local())?;
        Ok(if what == "trace_csv" { csv_file("records.csv", &text(&done, "name"), &text(&done, "text")) } else { reply(&done) })
    }

    fn dir_state(&self) -> J {
        let conf = self.conf_now();
        let path = conf.log_dir();
        json!({"configured": !strip(&conf.text("log_dir")).is_empty(), "records": records_of(&path, "kanban"), "records_old": records_of(&path, "KanbanSystem"), "path": path,
               "text_log": self.diary.path(), "writing_to": self.diary.records().map_or_else(String::new, |p| p.display().to_string()), "keep_days": KEEP_DAYS})
    }
    fn log_dir(&self, _: &Arc<Desk>, _: &Ask) -> Done {
        Ok(say(200, &self.dir_state()))
    }
    fn set_log_dir(&self, desk: &Arc<Desk>, ask: &Ask) -> Done {
        let done = self.settings(desk, "set_log_dir", ask, &get_json(ask))?;
        if done["status"] != 200 {
            return Ok(reply(&done));
        }
        let target = self.conf_now().log_dir();
        self.diary.reopen(&target);
        log::info(TRACE, &format!("記録の置き場所を変えました: {} → {target}", text(&done["body"], "before")));
        let mut said = format!("記録の置き場所を{}: {target}", if text(&done["body"], "path").is_empty() { "既定に戻しました" } else { "変えました" });
        let written = self.diary.path();
        if !written.starts_with(&Path::new(&target).display().to_string()) {
            said += &format!("(ただし書けないので一時フォルダへ書いています: {})", if written.is_empty() { "None" } else { &written });
        }
        let mut out = self.dir_state();
        (out["ok"], out["message"]) = (true.into(), said.into());
        Ok(say(200, &out))
    }

    // ---------------------------------------------------------------- 要求ごとの記録
    /// 思わぬ失敗。理由を画面へ返し、経緯を記録に残す
    fn failed(&self, ask: &Ask, number: &str, why: &str) -> Answer {
        let (at, api) = (format!("{} {}", ask.method, ask.path), ask.path.starts_with("/api/"));
        let plain = |status: u16, text: String| Answer::new(status, "text/html; charset=utf-8", text);
        if let Err(Trouble::Unreadable(why)) = self.conf_now().readable() {
            log::warn(APP, &format!("この端末の設定ファイルを読めないため断りました: {at}: {why}"));
            return if api { refuse(503, "settings_unreadable", &why) } else { plain(503, why) };
        }
        log::error(APP, &format!("想定外のエラー: {at}\n{why}"));
        if api {
            refuse(500, "internal", &format!("想定外のエラーで処理できませんでした: {why}(設定 →「記録」で 記録番号 {number} を開くと、原因の連鎖と直前の操作が見られます)"))
        } else {
            plain(500, format!("想定外のエラーが起きました(記録番号 {number})。設定 →「記録」で、その番号の記録を確かめてください。"))
        }
    }

    /// 断った・通した操作を残し、断りの答えに記録番号を付ける
    fn note(&self, ask: &Ask, asked: &J, number: &str, a: &mut Answer, took: Duration) {
        let (path, status) = (ask.path.as_str(), a.status);
        if !path.starts_with("/api/") || UNTRACED.iter().any(|p| path.starts_with(p)) {
            return;
        }
        let (at, ms) = (format!("{} {path}", ask.method), json!({"ms": took.as_millis() as u64}));
        if status < 400 {
            if ask.method == "POST" {
                self.diary.record(Entry { kind: "operation", what: &at, number, place: &at, request: asked.clone(), response: json!({"status": status}), extra: ms, ..Entry::default() });
            }
            return;
        }
        a.set("X-Record-Ref", number);
        let mut response = json!({"status": status});
        if let Some(mut v) = serde_json::from_slice::<J>(&a.body).ok().filter(|v| v["error"].is_object()) {
            let word = |k: &str| v["error"].get(k).cloned().unwrap_or_else(|| "".into());
            (response["code"], response["message"]) = (word("code"), word("message"));
            if v["error"].get("ref").is_none() {
                v["error"]["ref"] = number.into();
            }
            a.body = dumps(&v).into_bytes();
        }
        if status >= 500 {
            return; // エラーとして残してある
        }
        let (message, asks) = (text(&response, "message"), response["code"] == "locked"); // パスワードを訊くのは、ふつうの流れ
        let (kind, level) = if asks { ("operation", Level::Info) } else { ("refused", Level::Warning) };
        self.diary.record(Entry {
            kind, what: if message.is_empty() { format!("{status}") } else { message }.as_str(), level: Some(level), number, place: &at, request: asked.clone(), response, extra: ms, ..Entry::default()
        });
    }
}

/// ログの置き場所の中の、記録のフォルダ
fn records_of(folder: &str, tool: &str) -> String {
    join(&join(folder, tool), "記録")
}
