//! 日報の画面の道。断る順・記録の残し方・答えの形は、Flask のときと同じ。元: `app/__init__.py` `app/shell.py` `app/event_capture.py` `app/current.py`

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use minijinja::value::{Kwargs, Value};
use minijinja::{Error, ErrorKind, State};
use serde_json::{json, Map, Value as J};
use sha2::{Digest, Sha256};

use super::entry::clock::{date_text, Clock};
use super::front::{held, Nippou};
use super::small_doors::Flood;
use super::store::{Done, Store};
use super::test_mode;
use crate::event_log::{self, Record};
use crate::http::{self, same, Answer, Ask};
use crate::line_names;
use crate::log::{self, Level};
use crate::pyjson::{dumps, py_str};
use crate::pyjson::truthy;
use crate::pynum::{py_float, strip};
use crate::pystr::head;
use crate::templates::{fill, html_escape, quote, Pages};
use crate::ui_memory;

const APP: &str = "nippou.app";
const HEALTH: &str = "nippou.app.routes.health";
pub(super) const TAB: &str = "nippou.app.routes.tab";
const MAX_BODY: usize = 512 * 1024 * 1024;
const FRAME: &str = "frame-ancestors 'self' http://127.0.0.1:* http://localhost:*";
/// 「終了します」の答えが画面に届いてから閉じる
const SHUTDOWN_DELAY: Duration = Duration::from_millis(400);
const ALIVE_MS: u64 = 20_000;
/// 起動の合図がいる道
const TOKEN: [&str; 3] = ["/api/", "/report/", "/sound/"];
const NO_TOKEN: [&str; 2] = ["/api/health", "/api/alive"];
/// 書く順番を待たない道
const NO_LOCK: [&str; 3] = ["/api/jobs", "/api/alive", "/api/tab"];
/// 直の変わり目を確かめない道
const NO_ROLL: [&str; 4] = ["/static/", "/api/alive", "/api/health", "/sound/"];
/// 打てるタブだけが使える道と、その中で見るだけのもの
const TAB_HEADS: [&str; 3] = ["/api/entry/", "/api/staff/", "/api/formstop/"];
const TAB_PATHS: [&str; 8] = [
    "/api/settings/recall", "/api/settings/page", "/api/settings/back", "/api/settings/restore-shift", "/api/settings/import/apply", "/api/settings/backfill", "/api/records/backup/open",
    "/api/settings/removal/delete",
];
const TAB_READS: [&str; 6] = ["/api/entry/state", "/api/entry/lot", "/api/entry/check", "/api/entry/verify", "/api/staff/members", "/api/formstop/reasons"];
/// 待機画面の段
const STAGES: [(&str, &str); 4] = [("env", "実行環境を確認中"), ("prepare", "アプリを準備中"), ("connect", "接続を確認中"), ("done", "起動完了")];
const FAVICON: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" rx=\"6\" fill=\"#2f7d5f\"/><text x=\"16\" y=\"23\" font-size=\"20\" font-family=\"sans-serif\" text-anchor=\"middle\" fill=\"#ffffff\">日</text></svg>";
/// (鍵, 名前, 宛先, 説明, 一般の人にも出す)
const NAV: [(&str, &str, &str, &str, bool); 8] = [
    ("entry", "日報入力", "/", "打って、この端末に保存する", true), ("gw", "梱包資材重量計算", "/gw", "資材の重量を出す", true), ("vc", "VC長さ計算", "/vc", "VCフィルムの残り長さ・枚数・早見表", true),
    ("records", "記録を見る", "/records", "紙を見る・過去の直を呼び出す", false), ("graph", "集計・グラフ", "/graph", "グラフで見る(直別・期間の推移)", true), ("agg", "集計管理", "/agg", "表で見る(ロット別・直別・日別)", false),
    ("standard", "標準作業時間", "/standard-time", "同じ条件の作業時間を見る・比べる", false), ("settings", "設定・管理者", "/settings", "共有へ保存する・環境を整える", true),
];

/// 1つの要求。手元DB は、使うときに1度だけ開く
pub(super) struct Req<'a> {
    pub ask: &'a Ask,
    pub now: chrono::NaiveDateTime,
    /// 道の中の、替わるところ
    pub parts: Vec<String>,
    asked: Record,
    from: Instant,
    path: PathBuf,
    store: OnceCell<Store>,
    /// 出来事は、もう残した
    noted: std::cell::Cell<bool>,
}

impl Req<'_> {
    pub fn store(&self) -> Done<&Store> {
        if self.store.get().is_none() {
            let _ = self.store.set(Store::make(&self.path).map_err(|e| e.to_string())?);
        }
        self.store.get().ok_or_else(|| "手元DBを開けません".into())
    }
    /// 送られてきた JSON(辞書でなければ空)
    pub fn body(&self) -> Map<String, J> {
        self.ask.fields()
    }
    pub fn arg(&self, name: &str) -> &str {
        self.ask.arg(name).unwrap_or("")
    }
    pub fn part(&self, i: usize) -> &str {
        self.parts.get(i).map_or("", String::as_str)
    }
    pub fn asked(&self) -> &Record {
        &self.asked
    }
    pub fn settled(&self) {
        self.noted.set(true);
    }
    pub fn tab(&self) -> String {
        head(strip(self.ask.head("x-tab")), 80).into()
    }
}

pub(super) type Out = Done<Answer>;
/// (呼び方, 道, 中身)。`<…>` は替わるところ
pub(super) type Way = (&'static str, &'static str, fn(&Nippou, &Req) -> Out);

const WAYS: &[Way] = &[("GET", "/api/health", Nippou::health), ("POST", "/api/alive", |_, _| Ok(say(200, &json!({"ok": true, "watching": false})))), ("POST", "/api/shutdown", Nippou::shutdown)];

/// 道の中の替わるところ。合わなければ `None`
fn fits(way: &str, path: &str) -> Option<Vec<String>> {
    let (way, path): (Vec<&str>, Vec<&str>) = (way.split('/').collect(), path.split('/').collect());
    let hole = |w: &str| w.starts_with('<');
    (way.len() == path.len() && way.iter().zip(&path).all(|(w, p)| if hole(w) { !p.is_empty() } else { w == p }))
        .then(|| way.iter().zip(&path).filter(|(w, _)| hole(w)).map(|(_, p)| p.to_string()).collect())
}

pub(super) fn say(status: u16, v: &J) -> Answer {
    Answer::json_ascii(status, v)
}
pub(super) fn refuse(status: u16, code: &str, message: &str) -> Answer {
    say(status, &json!({"error": {"code": code, "message": message}}))
}
/// どの欄の誤りかも添えて断る
pub(super) fn refuse_at(status: u16, code: &str, message: &str, field: &str) -> Answer {
    say(status, &json!({"error": {"code": code, "message": message, "field": field}}))
}
fn changes(ask: &Ask) -> bool {
    !["GET", "HEAD", "OPTIONS"].contains(&ask.method.as_str())
}
fn starts(path: &str, heads: &[&str]) -> bool {
    heads.iter().any(|h| path.starts_with(h))
}
fn tab_guarded(ask: &Ask) -> bool {
    let p = ask.path.as_str();
    changes(ask) && (TAB_PATHS.contains(&p) || starts(p, &TAB_HEADS) && !TAB_READS.contains(&p))
}

/// 型紙・部品の印・画面ごとの小さな覚え
pub(super) struct Doors {
    pages: Pages,
    boot: Option<String>,
    tokens_css: String,
    pub stamp: String,
    line_labels: String,
    /// 画面のエラーが続くときの、受け取る数の上限
    pub flood: Flood,
}

impl Doors {
    pub fn new(tool: &Path, version: &str) -> Self {
        let app = tool.join("app");
        let mut pages = Pages::new(&app.join("templates"), "").ascii();
        // 部品の宛先の印は、画面ごと(`?_r=` で取り直したときだけ違う)
        pages.env().add_function("url_for", |state: &State, endpoint: String, more: Kwargs| -> Result<String, Error> {
            if let Some(page) = [("gw.index", "/gw"), ("gw.records", "/gw/records")].iter().find(|p| p.0 == endpoint) {
                return Ok(page.1.into());
            }
            if endpoint != "static" {
                return Err(Error::new(ErrorKind::InvalidOperation, format!("知らない宛先です: {endpoint}")));
            }
            let stamp = state.lookup("_stamp").map_or_else(String::new, |v| v.to_string());
            Ok(format!("/sv/{}/{}", quote(&stamp, b"_.-~"), quote(&more.get::<String>("filename")?, b"_.-~/")))
        });
        super::entry_doors::add_functions(pages.env());
        pages.env().add_filter("line_label", |code: Value, number: Option<Value>| {
            let text = |v: &Value| if v.is_none() || v.is_undefined() { String::new() } else { v.to_string() };
            line_names::label(&text(&code), &number.as_ref().map_or_else(String::new, text))
        });
        let names = |of: fn(&line_names::LineName) -> &'static str| line_names::DEFINITIONS.iter().map(move |d| (of(d).to_string(), J::from(d.official)));
        let labels: Map<String, J> = names(|d| d.old).chain(names(|d| d.official)).collect();
        Self {
            pages, boot: std::fs::read_to_string(app.join("templates").join("boot_screen.html")).ok(), tokens_css: std::fs::read_to_string(app.join("static").join("css").join("tokens.css")).unwrap_or_default(),
            stamp: stamp(&app.join("static"), version), line_labels: dumps(&J::Object(labels)), flood: Flood::default(),
        }
    }
}

/// 並べる順。Python の `sorted(道)` と同じで、Windows では大文字と小文字を分けない
fn order(path: &Path, win: bool) -> Vec<String> {
    path.components().map(|c| c.as_os_str().to_string_lossy()).map(|c| if win { c.to_lowercase() } else { c.into_owned() }).collect()
}

/// 部品一式の中身の印
fn stamp(folder: &Path, version: &str) -> String {
    fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
        for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()) {
            if p.is_dir() { walk(&p, out) } else { out.insert(p); }
        }
    }
    let (mut files, mut digest) = (BTreeSet::new(), Sha256::new());
    walk(folder, &mut files);
    if files.is_empty() {
        return version.into();
    }
    let mut files: Vec<_> = files.into_iter().collect();
    files.sort_by_key(|p| order(p.strip_prefix(folder).unwrap_or(p), cfg!(windows)));
    for p in &files {
        digest.update(p.strip_prefix(folder).unwrap_or(p).to_string_lossy().as_bytes());
        match std::fs::read(p) {
            Ok(bytes) => digest.update(bytes),
            Err(_) => return version.into(),
        }
    }
    let hex: String = digest.finalize().iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{version}-{hex}")
}

/// いまのラインの、いまの直
pub(super) struct Current {
    pub clock: Clock,
    /// (報告日, ライン, 直)
    pub key: (String, String, String),
}

impl Nippou {
    pub(super) fn reply(&self, ask: &Ask) -> Answer {
        if ask.body.len() > MAX_BODY {
            return http::too_large(512);
        }
        if !self.is_ready() {
            return log::with(self.sink(Record::new()), || self.waiting(ask));
        }
        let number = format!("{:08x}", crate::inspection::out::random_below(1 << 32));
        let screen = Some(ask.head("x-screen")).filter(|s| !s.is_empty()).unwrap_or(if ask.path.starts_with("/api/") { "" } else { &ask.path });
        let asked: Record = [("screen", screen.to_string()), ("tab", ask.head("x-tab").into()), ("request", number), ("action", format!("{} {}", ask.method, ask.path))].map(|(k, v)| (k.to_string(), J::from(v))).into_iter().collect();
        let req = Req { ask, now: self.now(), parts: vec![], asked, from: Instant::now(), path: self.conf.sqlite_path(), store: OnceCell::new(), noted: std::cell::Cell::new(false) };
        let mut a = log::with(self.sink(req.asked.clone()), || {
            let (mut req, mut one) = (req, None);
            let done = catch_unwind(AssertUnwindSafe(|| self.pass(&mut req, &mut one))).unwrap_or_else(|_| Err("思わぬ失敗".into()));
            let a = done.unwrap_or_else(|why| self.failed(&req, &why));
            if tab_guarded(ask) && a.status < 400 {
                held(&self.tabs).note_write(&req.tab(), self.desk.now().awake);
            }
            drop(one);
            if self.desk.queued.swap(false, Ordering::SeqCst) {
                self.back_up_soon();
            }
            self.record(&req, &a);
            a
        });
        a.set("X-Content-Type-Options", "nosniff");
        a.set("Content-Security-Policy", FRAME);
        a.set("Referrer-Policy", "no-referrer");
        if ask.path.starts_with("/static/") {
            a.set("Cache-Control", "no-cache"); // 無いファイルの返事(あるファイルは外枠が返す)
        } else {
            a.set("Cache-Control", "no-store");
            a.set("Pragma", "no-cache");
            a.set("Expires", "0");
        }
        if ask.method == "HEAD" {
            a.body.clear();
        }
        a
    }

    /// 記録の書き先。呼んだ側が決めていれば、そちら
    fn sink(&self, asked: Record) -> log::Local {
        log::here().unwrap_or_else(|| self.diary.sink(asked))
    }

    // ---------------------------------------------------------------- 準備ができるまで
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
                    "app_id": self.app.text("app_id"), "display_name": self.app.text("display_name"), "version": self.app.version(), "port": self.app.int("server.port"), "pid": std::process::id(),
                    "ready": false, "stage": s.text, "stage_key": s.key, "startup_error": s.error, "uptime_sec": self.uptime(), "job": null}))
            }
            "/api/shutdown" => {
                if ask.method != "POST" || !self.token_ok(ask) {
                    return raw(403, json!({"stopped": false, "error": {"code": "forbidden", "message": "起動トークンが違います"}}));
                }
                if ask.json(true).is_some_and(|b| truthy(&b["check"])) {
                    return raw(200, json!({"stopped": false, "can_stop": true}));
                }
                log::info("nippou.launch.boot_server", "待機画面で停止要求を受け付けました(本体はまだ/組み立てに失敗)");
                self.stop_soon();
                raw(200, json!({"stopped": true, "message": "終了します"}))
            }
            path if path.starts_with("/api/") => raw(503, json!({"error": {"code": "starting", "message": "起動しています。しばらくお待ちください。"}})),
            path => {
                let mut a = Answer::html(self.boot_page(path));
                a.set("Cache-Control", "no-store");
                a
            }
        }
    }

    fn boot_page(&self, home: &str) -> String {
        let name = html_escape(&self.app.text("display_name"));
        let config = json!({"token": self.setup.token, "appId": self.app.text("app_id"), "pollMs": self.app.int("monitoring.job_poll_ms").max(150), "homeUrl": home, "stages": STAGES.map(|(k, _)| k)});
        let Some(page) = &self.doors.boot else { return format!("<!doctype html><meta charset=\"utf-8\"><title>{name}</title><p>起動しています。</p>") };
        fill(page, &[
            ("display_name", name), ("version_label", html_escape(&self.app.version_label())), ("tokens_css", self.doors.tokens_css.clone()),
            ("stages_html", STAGES.iter().map(|(k, label)| format!("<li data-key=\"{k}\"><span class=\"dot\"></span><span class=\"t\">{label}</span></li>")).collect()),
            ("home", html_escape(home)), ("config", dumps(&config)), ("log_dir_js", dumps(&self.diary.folder().into())),
        ])
    }

    // ---------------------------------------------------------------- 断る順
    fn token_ok(&self, ask: &Ask) -> bool {
        same(Some(ask.head("x-tool-token")).filter(|t| !t.is_empty()).unwrap_or(ask.arg("t").unwrap_or("")), &self.setup.token)
    }
    fn guarded(&self, ask: &Ask) -> Option<Answer> {
        let (path, host) = (ask.path.as_str(), ask.head("host"));
        if !["127.0.0.1", "localhost", "app.localhost"].contains(&host.split(':').next().unwrap_or("")) {
            log::warn(APP, &format!("Host不一致で拒否: {host}"));
            return Some(refuse(400, "bad_host", "このアドレスからは利用できません"));
        }
        if !starts(path, &TOKEN) {
            return None;
        }
        let site = ask.head("sec-fetch-site");
        if !["", "same-origin", "none"].contains(&site) {
            log::warn(APP, &format!("別オリジンからの要求を拒否: {site} {path}"));
            return Some(refuse(403, "cross_origin", "別のページからは利用できません"));
        }
        if !NO_TOKEN.contains(&path) && !self.token_ok(ask) {
            log::warn(APP, &format!("トークン不一致で拒否: {path}"));
            return Some(refuse(401, "bad_token", "この画面は無効になりました。アプリを開き直してください"));
        }
        None
    }

    /// 打てないタブ・古い画面からの書き込みを断る
    fn other_tab(&self, req: &Req) -> Option<Answer> {
        if !tab_guarded(req.ask) {
            return None;
        }
        let (tab, mut desk, path) = (req.tab(), held(&self.tabs), &req.ask.path);
        if !desk.may_edit(&tab, self.desk.now().awake) {
            log::warn(APP, &format!("打てないタブからの書き込みを断りました: {path}"));
            return Some(refuse(409, "other_tab", "この日報は、もう1つのタブで開いています。打てるのは1つだけです ── 打ちたいときは、この画面の「このタブで入力する」を押してください"));
        }
        if !(req.body().get("rows").is_some_and(truthy) && desk.stale(&tab)) {
            return None;
        }
        log::warn(APP, &format!("古い画面からの書き込みを断りました: {path}"));
        Some(refuse(409, "stale_tab", "この画面を開いたあとに、別のタブで保存されています。上書きしないよう、この画面を読み直します"))
    }

    fn pass<'n>(&'n self, req: &mut Req, one: &mut Option<MutexGuard<'n, ()>>) -> Out {
        let (ask, path) = (req.ask, req.ask.path.as_str());
        if let Some(no) = self.guarded(ask) {
            return Ok(no);
        }
        if path == ui_memory::PATH {
            let (status, v) = ui_memory::respond(&self.memory, ask);
            return Ok(say(status, &v));
        }
        if let Some(no) = self.other_tab(req) {
            return Ok(no);
        }
        if changes(ask) && !starts(path, &NO_LOCK) {
            *one = Some(held(&self.writing));
            // 待っているあいだに、打てるタブが替わったかもしれない
            if let Some(no) = self.other_tab(req) {
                return Ok(no);
            }
        }
        if !starts(path, &NO_ROLL) {
            if !starts(path, &NO_LOCK) && !path.starts_with("/api/progress") {
                let read = req.store().and_then(|store| self.times.refresh_if_changed(&self.conf, &self.copier, store, self.desk.now().mono, self.now()));
                if let Err(why) = read {
                    log::error(APP, &format!("マスタの直の時間を読み直せませんでした\n{why}"));
                }
            }
            match req.store().and_then(Store::shift_rows).map(|rows| held(&self.work).roll_over(&rows, req.now)) {
                Ok(note) if note.is_empty() => {}
                Ok(note) => log::info(APP, &note),
                Err(why) => log::error(APP, &format!("直の変わり目を確かめられませんでした\n{why}")),
            }
        }
        self.route(req)
    }

    fn route(&self, req: &mut Req) -> Out {
        let (path, method) = (req.ask.path.as_str(), if req.ask.method == "HEAD" { "GET" } else { &req.ask.method });
        let all = || [WAYS, super::small_doors::WAYS, super::entry_doors::WAYS, super::agg_doors::WAYS, super::graph_doors::WAYS, super::calc_doors::WAYS, super::master_doors::WAYS, super::removal::WAYS, super::settings_doors::WAYS, super::work_doors::WAYS, super::push_doors::WAYS, super::import_doors::WAYS, super::records_doors::WAYS].into_iter().flatten();
        let found: Vec<(&Way, Vec<String>)> = all().filter_map(|w| Some((w, fits(w.1, path)?))).collect();
        // 替わるところの無い道が先
        let least = found.iter().map(|f| f.1.len()).min();
        let found: Vec<_> = found.into_iter().filter(|f| Some(f.1.len()) == least).collect();
        if found.is_empty() {
            return Ok(refuse(404, "not_found", if path.starts_with("/api/") { "その操作はありません" } else { "ページが見つかりません" }));
        }
        match found.iter().find(|f| f.0.0 == method) {
            Some((way, parts)) => {
                req.parts.clone_from(parts);
                way.2(self, req)
            }
            None => {
                let methods: Vec<&str> = found.iter().map(|f| f.0.0).collect();
                let mut a = if method == "OPTIONS" { Answer::new(200, "text/html; charset=utf-8", "") } else { http::not_allowed() };
                let heads = if methods.contains(&"GET") { vec!["HEAD"] } else { vec![] };
                a.set("Allow", [methods, heads, vec!["OPTIONS"]].concat().join(", "));
                Ok(a)
            }
        }
    }

    // ---------------------------------------------------------------- 出来事に残す
    fn told(&self, req: &Req, status: u16) -> J {
        let ask = req.ask;
        let form = || -> Map<String, J> { ask.form().iter().filter(|p| p.filename.is_empty()).map(|p| (p.name.clone(), String::from_utf8_lossy(p.content).into_owned().into())).collect() };
        let files: Vec<String> = ask.form().iter().filter(|p| !p.filename.is_empty()).map(|p| p.filename.clone()).collect();
        let sent = if ask.method == "GET" {
            J::Object(ask.query.iter().filter(|(k, _)| k != "t").map(|(k, v)| (k.clone(), v.as_str().into())).collect())
        } else if files.is_empty() {
            ask.json(false).unwrap_or_else(|| J::Object(form()))
        } else {
            let mut all = Map::from_iter([("files".to_string(), json!(files))]);
            all.extend(form());
            J::Object(all)
        };
        let data = if ask.method == "GET" { J::Null } else { ask.json(false).unwrap_or(J::Null) };
        json!({"status": status, "ms": req.from.elapsed().as_millis() as u64, "input": if truthy(&sent) { J::Object(event_log::summarize_input(&sent)) } else { json!({}) },
            "label": event_log::request_label(&ask.method, &ask.path, &data)})
    }

    fn record(&self, req: &Req, a: &Answer) {
        let (ask, status) = (req.ask, i64::from(a.status));
        if req.noted.get() || !event_log::should_record(&ask.method, &ask.path, status, ask.head("x-quiet") == "1") {
            return;
        }
        let (kind, mut fields) = (event_log::kind_of_status(status), self.told(req, a.status));
        if kind != "op" {
            let body = a.headers.iter().any(|(k, v)| k == "Content-Type" && v.contains("json")).then(|| serde_json::from_slice::<J>(&a.body).ok()).flatten().unwrap_or(J::Null);
            fields["message"] = [&body["error"]["message"], &body["message"]].into_iter().find(|v| truthy(v)).map(py_str).unwrap_or_default().into();
        }
        self.diary.record(kind, "", self.now(), fields, &req.asked);
    }

    /// 思わぬ失敗。番号を付けて残し、画面へはその番号を出す
    fn failed(&self, req: &Req, why: &str) -> Answer {
        let (now, ask) = (self.now(), req.ask);
        let id = self.diary.new_id("error", now);
        let message = format!("思わぬエラーが起きました(エラー番号 {id})。もう一度押しても同じなら、この番号を管理者に伝えてください。設定・管理者の「ログ」でこのときの様子を見られます。");
        let mut fields = self.told(req, 500);
        (fields["message"], fields["cause"], fields["where"]) = (message.as_str().into(), why.into(), APP.into());
        self.diary.record("error", &id, now, fields, &req.asked);
        req.settled();
        self.diary.plain("nippou.app.events", Level::Error, &format!("[{id}] 予期しないエラー: {} {}\n{why}", ask.method, ask.path));
        if ask.path.starts_with("/api/") {
            return say(500, &json!({"error": {"code": "internal", "message": message, "event_id": id}}));
        }
        let mut a = Answer::html(format!(
            "<!doctype html><html lang='ja'><head><meta charset='utf-8'><meta name='viewport' content='width=device-width,initial-scale=1'><title>エラー</title><style>\
             :root{{--bg:#fff;--fg:#1d2433;--line:#c9ced8;--accent:#b42318}}@media (prefers-color-scheme:dark){{:root{{--bg:#141820;--fg:#e6e9ef;--line:#3a4252;--accent:#ff8a7a}}}}\
             body{{background:var(--bg);color:var(--fg);font-family:sans-serif;margin:0;padding:32px 16px}}main{{max-width:640px;margin:0 auto}}h1{{font-size:20px;color:var(--accent)}}\
             code{{font-size:18px;font-weight:bold;border:1px solid var(--line);padding:2px 8px;border-radius:4px}}a{{color:inherit}}</style></head><body><main>\
             <h1>思わぬエラーが起きました</h1><p>エラー番号 <code>{id}</code></p><p>{message}</p><p><a href='/'>日報入力へ戻る</a> ・ <a href='/settings?tab=logs'>ログを見る</a></p></main></body></html>"));
        a.status = 500;
        a
    }

    // ---------------------------------------------------------------- いまの直
    pub(super) fn current(&self, req: &Req) -> Done<Current> {
        let (rows, work) = (req.store()?.shift_rows()?, held(&self.work));
        let (clock, day, r, a) = (work.clock(&rows), work.day_shift(), &work.recall, &work.anchor);
        let key = if r.active {
            (r.date.clone(), r.line.clone(), r.shift.clone())
        } else if a.filled() && a.line == work.line {
            (a.date.clone(), a.line.clone(), a.shift.clone())
        } else {
            (date_text(clock.today(req.now, day)), work.line.clone(), clock.now(req.now, day))
        };
        Ok(Current { clock, key })
    }

    // ---------------------------------------------------------------- 画面の外枠
    /// 画面を組み立てる。`more` は、その画面の値
    pub(super) fn page(&self, req: &Req, template: &str, active: &str, ribbon: J, more: J) -> Out {
        let retry = Some(req.arg("_r")).filter(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit())).map_or_else(String::new, |r| format!("-r{r}"));
        let (every, unsent) = (self.rights.all_tabs(), self.unsent(req));
        let nav: Vec<J> = NAV.iter().zip(1..).map(|((key, label, url, note, limited), no)| {
            let badge = if *key == "settings" && unsent > 0 { format!("共有へ未送信 {unsent}直ぶん") } else { String::new() };
            json!({"key": key, "label": label, "url": url, "note": note, "no": no, "badge_kind": if badge.is_empty() { "todo" } else { "alert" }, "badge": badge, "ready": true, "full_only": !limited, "hidden": !limited && !every})
        }).collect();
        let mut all = json!({
            "active": active, "nav": nav, "display_name": self.app.text("display_name"), "version_label": self.app.version_label(), "static_stamp": self.doors.stamp, "favicon": FAVICON, "token": self.setup.token,
            "app_id": self.app.text("app_id"), "ribbon": if ribbon.is_null() { json!({"report_date": "—", "line": "—", "shift": "—", "page": "—", "chips": []}) } else { ribbon },
            "health_poll_ms": self.app.int("monitoring.health_poll_seconds") * 1000, "alive_poll_ms": ALIVE_MS, "test_band": self.test_band(req), "line_labels_json": self.doors.line_labels,
            "_stamp": format!("{}{retry}", self.doors.stamp)});
        if let (Some(all), J::Object(more)) = (all.as_object_mut(), more) {
            all.extend(more);
        }
        let memory = self.memory.tag(&self.setup.token, ui_memory::shell_theme(&self.setup.alltools_settings));
        self.doors.pages.render(template, &all, &[("ui_memory_tag", memory)]).map(Answer::html)
    }

    /// 共有へ出していない直の数
    fn unsent(&self, req: &Req) -> usize {
        req.store().and_then(Store::unsent_shifts).map_or(0, |all| all.into_iter().collect::<BTreeSet<_>>().len())
    }

    /// テストモードの帯
    pub(super) fn test_band(&self, req: &Req) -> J {
        let state = held(&self.test).json();
        let active = state["active"] == true;
        let mut out = json!({"active": active, "text": if active { test_mode::BAND } else { "" }, "since": state["since_text"], "note": "", "shift_test": false});
        let look = || -> Done<(super::store::Key, bool, bool)> {
            let (key, store) = (self.current(req)?.key, req.store()?);
            let marks = store.test_marks(&key)?;
            Ok((key, !marks.is_empty(), marks.contains(&true)))
        };
        if let Ok((key, saved, test)) = look() {
            if ![&key.0, &key.1, &key.2].iter().any(|k| k.is_empty()) {
                out["shift_test"] = test.into();
                let name = format!("いまの直({} {})は", key.0, key.2);
                if active && saved && !test {
                    out["note"] = format!("{name}テストモードに入る前からある直なので、保存しても普通の直のままです").into();
                } else if !active && test {
                    out["text"] = format!("{name}テストデータです(テストモードで作った直。保存しても集計には入りません)").into();
                }
            }
        }
        out["shown"] = (out["text"] != "").into();
        out
    }

    // ---------------------------------------------------------------- 生きているか・終わる
    fn uptime(&self) -> f64 {
        (self.began.elapsed().as_secs_f64() * 10.0).round() / 10.0
    }
    fn health(&self, req: &Req) -> Out {
        let (names, remote) = (self.desk.running.labels(), self.remote.from_query(|name| req.ask.arg(name).map(String::from)));
        let s = held(&self.stage);
        Ok(say(200, &json!({
            "app_id": self.app.text("app_id"), "display_name": self.app.text("display_name"), "version": self.app.version(), "stamp": self.doors.stamp, "app_root": self.setup.dir.display().to_string(),
            "port": self.app.int("server.port"), "pid": std::process::id(), "ready": s.ready, "stage": s.text, "stage_key": s.key, "startup_error": s.error, "uptime_sec": self.uptime(), "home_url": "/",
            "job": if names.is_empty() { J::Null } else { json!({"label": names.join("、")}) }, "screens": null, "remote_stop": remote})))
    }

    fn stop_soon(&self) {
        self.aside(|me| {
            std::thread::sleep(SHUTDOWN_DELAY);
            me.stop();
        });
    }
    fn shutdown(&self, req: &Req) -> Out {
        let (body, running) = (req.body(), self.desk.running.labels());
        let on = |k: &str| body.get(k).is_some_and(truthy);
        let force = on("force");
        if !running.is_empty() && !force {
            return Ok(say(409, &json!({"stopped": false, "reason": "busy", "running": running, "message": "実行中の処理があります。中断して終了しますか?"})));
        }
        if on("check") {
            let failed = if force { self.remote.keep_for_force() } else { String::new() };
            return Ok(if failed.is_empty() { say(200, &json!({"stopped": false, "can_stop": true})) } else { say(409, &json!({"stopped": false, "reason": "keep_failed", "running": [failed], "message": failed})) });
        }
        log::info(HEALTH, &format!("停止要求を受け付けました (force={})", py_str(&force.into())));
        self.stop_soon();
        Ok(say(200, &json!({"stopped": true, "message": "終了します"})))
    }
}

/// `float(値)`。読めなければ `None`
pub(super) fn number_of(v: Option<&J>) -> Option<f64> {
    match v? {
        J::Number(n) => n.as_f64(),
        J::String(t) => py_float(t),
        J::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 部品を並べる順は今までと同じ() {
        // Python の sorted(PureWindowsPath(..)) と sorted(PurePosixPath(..)) の答え
        let names = ["v/three/three.js", "v/three/LICENSE.txt", "v/three.js", "v/three/OrbitControls.js", "a_b/x", "aB/x"];
        let sorted = |win| {
            let mut all = names;
            all.sort_by_key(|n| order(Path::new(n), win));
            all
        };
        assert_eq!(sorted(true), ["a_b/x", "aB/x", "v/three/LICENSE.txt", "v/three/OrbitControls.js", "v/three/three.js", "v/three.js"]);
        assert_eq!(sorted(false), ["aB/x", "a_b/x", "v/three/LICENSE.txt", "v/three/OrbitControls.js", "v/three/three.js", "v/three.js"]);
    }
}
