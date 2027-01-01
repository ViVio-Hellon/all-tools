//! 設定画面(元: `app/routes/settings.py`)。
//!
//! 送り元・画面の錠は、Python が確かめたあと。ここは管理者パスワードを確かめ、返す本文(`status` `body`)を決める。
//! 設定ファイル・配布設定・端末の選択(モード・担当ライン)に書くのは、受け渡したあとは、ここだけ

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value as J};

use super::access::{self, ensure_table, grant_for, mark_line_applied, path_problem, read_rules, Grant};
use super::board::{err, mode_name, truthy};
use super::conf::{hash_password, item, Conf, Facts, Trouble};
use super::desk::{Desk, SITE, VIEW, WAREHOUSE};
use super::lines::{display_name, is_kanban_table, line_info, table_name_for, LINE_MASTER, TABLE_PREFIX};
use super::presence::registered_line;
use super::refresh::{self, file_time};
use super::shared::{is_usable, kanban_tables_in, not_kanban_reason, SharedDb};
use super::store::{source_key, Fail, MAX_SYNC_ATTEMPTS};
use super::sync::{self, Imported, HISTORY, TABLE_MISSING};
use super::{browse, line_names, panel, site};
use crate::access_rights::TABLE_NAME;
use crate::inspection::browse::suffix;
use crate::log;
use crate::pyjson::{py_repr, py_str};
use crate::pynum::{py_int, strip};
use crate::pyos::{self, error_text, file_name};
use crate::pypath::{parent_text, path_text};

const NAME: &str = "kanban.app.routes.settings";
const START: &str = "kanban.launcher";
/// 守られた操作をこれだけしなかったら、鍵を閉める
const IDLE: Duration = Duration::from_secs(30 * 60);
const MODE_META: &str = "device_mode";
const VIEW_SITE_META: &str = "device_view_site";
/// 併用を、管理者パスワードで決めた印
const BY_ADMIN: &str = "admin";
const ACCESS: &str = "access";
const MODES: [&str; 3] = [SITE, WAREHOUSE, VIEW];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 設定画面の受け持ち。この PC の事情・権限・管理者パスワードの鍵
pub struct Office {
    facts: Facts,
    grant: Mutex<Arc<Grant>>,
    /// 鍵が閉まる時刻
    key: Mutex<Option<Instant>>,
    /// 起動したときの、アクセス権限の置き場所(併用を始めるとき、表を用意する相手)
    access_at_start: String,
}
impl Office {
    pub fn new(given: &J, desk: &Desk) -> Self {
        let facts = Facts::new(given);
        let path = Conf::load(&facts).access();
        let grant = grant_for(&SharedDb { path: path.clone(), ..(*desk.shared()).clone() }, &desk.store, &facts.me);
        Self { facts, grant: Mutex::new(Arc::new(grant)), key: Mutex::default(), access_at_start: path }
    }
    pub fn grant(&self) -> Arc<Grant> {
        lock(&self.grant).clone()
    }
    fn unlock(&self) {
        *lock(&self.key) = Some(Instant::now() + IDLE);
    }
    /// 閉まるまでの残り。閉まっていれば `None`。`touch` なら、使ったとして延ばす
    fn left(&self, touch: bool) -> Option<Duration> {
        let (mut key, now) = (lock(&self.key), Instant::now());
        *key = key.filter(|until| now < *until);
        if touch && key.is_some() {
            *key = Some(now + IDLE);
        }
        key.map(|until| until - now)
    }
    fn lock_state(&self) -> J {
        let left = self.left(false);
        json!({"admin_unlocked": left.is_some(), "admin_unlock_remaining_sec": left.map_or(0, |l| l.as_secs()), "admin_idle_lock_min": IDLE.as_secs() / 60})
    }
}

/// `Err` は断り(答えと同じ形)・設定ファイルを読めない・思わぬ失敗
enum Stop {
    Say(u16, J),
    Unreadable(String),
    Broken(String),
}
impl From<Fail> for Stop {
    fn from(e: Fail) -> Self {
        Self::Broken(e.into())
    }
}
impl From<String> for Stop {
    fn from(e: String) -> Self {
        Self::Broken(e)
    }
}
impl From<Trouble> for Stop {
    fn from(e: Trouble) -> Self {
        match e {
            Trouble::Unreadable(t) => Self::Unreadable(t),
            Trouble::Io(t) => Self::Broken(t),
        }
    }
}
type Page<T = J> = Result<T, Stop>;

fn say<T>(status: u16, code: &str, message: impl AsRef<str>, field: &str) -> Page<T> {
    Err(Stop::Say(status, err(code, message.as_ref(), field)))
}
fn join(mut a: J, b: J) -> J {
    if let (Some(a), J::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}
fn not_writable<T>(done: Result<T, Trouble>) -> Page<T> {
    done.or_else(|e| say(500, "not_writable", format!("設定を書けませんでした: {e}"), ""))
}
fn is_line(code: &str) -> bool {
    line_info(code).is_some()
}
/// 置き場所の言い方
fn or_usual(path: &str) -> &str {
    if path.is_empty() { "(既定)" } else { path }
}
fn moved(path: &str) -> &str {
    if path.is_empty() { "既定に戻しました" } else { "変えました" }
}

/// 1回の要求
struct Ask<'a> {
    desk: &'a Arc<Desk>,
    office: &'a Office,
    facts: &'a Facts,
    args: &'a J,
    body: J,
}

/// 名前の要求に答える。`scene` は、答えたあとの担当ラインと併用
pub fn answer(desk: &Arc<Desk>, office: &Office, given: &J) -> Result<J, String> {
    let ask = Ask { desk, office, facts: &office.facts, args: &given["args"], body: if truthy(&given["body"]) { given["body"].clone() } else { json!({}) } };
    if !ask.body.is_object() {
        return Err("本文の形が違います".into());
    }
    let (status, body) = match ask.route(given["route"].as_str().unwrap_or("")) {
        Ok(body) => (200, body),
        Err(Stop::Say(status, body)) => (status, body),
        Err(Stop::Unreadable(why)) => {
            log::warn("kanban.app", &format!("この端末の設定ファイルを読めないため断りました: {}: {why}", given["at"].as_str().unwrap_or("")));
            (503, err("settings_unreadable", &why, ""))
        }
        Err(Stop::Broken(why)) => return Err(why),
    };
    let (line, view_site) = desk.scene();
    Ok(json!({"status": status, "body": body, "scene": {"line": line, "view_site": view_site, "shared": desk.shared().path}}))
}

impl Ask<'_> {
    fn route(&self, name: &str) -> Page {
        match name {
            "state" => self.state(),
            "set_mistake_minutes" => self.set_mistake_minutes(),
            "table_refresh_plan" => {
                self.admin()?;
                Ok(json!({"plan": self.plan(&self.text("path"))?}))
            }
            "table_refresh_run" => self.table_refresh(),
            "plan" => self.plan(&self.text("path")), // 落としたファイルを仕事用のフォルダへ写したあと(写すのは Python)
            "set_log_dir" => self.set_log_dir(),
            "check" => self.admin().map(|()| json!({"ok": true})),
            "distribution_export" => {
                let items: Vec<String> = self.body["items"].as_array().into_iter().flatten().map(py_str).collect();
                self.admin()?;
                self.distribution(site::export(self.facts, &items, self.desk.store.now()))
            }
            "distribution_reapply" => self.reapply(),
            "distribution_remove" => {
                self.admin()?;
                self.distribution(site::remove(self.facts))
            }
            "save_behavior" => self.save_behavior(),
            "admin_state" => Ok(join(self.password_state(&self.conf()), self.office.lock_state())),
            "admin_unlock" => {
                if self.text("password").is_empty() {
                    return say(400, "bad_password", "パスワードを入れてください", "password");
                }
                self.admin()?;
                log::info(NAME, "管理者パスワードで認証しました");
                Ok(join(join(json!({"ok": true, "message": "認証しました。"}), self.password_state(&self.conf())), self.office.lock_state()))
            }
            "admin_lock_now" => {
                *lock(&self.office.key) = None;
                log::info(NAME, "管理者パスワードの認証を解除しました");
                Ok(join(json!({"ok": true, "message": "認証を解除しました。"}), self.office.lock_state()))
            }
            "verify" => self.admin().map(|()| json!({"ok": true})),
            "change_password" => self.change_password(),
            "set_mode" => self.set_mode(),
            "set_view_site" => self.set_view_site(),
            "access_state" => self.access_state(),
            "set_access_db_path" => self.set_access_path(),
            "history_db_status" => Ok(self.history(&self.conf(), true)),
            "set_history_db_path" => self.set_history_path(),
            "set_csv_dir" => self.set_csv_dir(),
            "set_line" => self.set_line(),
            "set_shared_db_path" => self.set_shared_path(),
            "shared_db_status" => {
                let conf = self.conf();
                Ok(json!({"path": conf.shared(), "configured": conf.has("shared_db_path"), "problem": shared_problem(&conf.shared())}))
            }
            "file_places" => Ok(self.places(&self.conf())),
            "discard_failed" => self.discard_failed(),
            "retry_failed" => {
                self.admin()?;
                let n = self.desk.store.retry_failed()?;
                if n > 0 {
                    self.desk.changed();
                }
                Ok(json!({"ok": true, "retried": n, "message": if n > 0 { format!("{n} 件をもう一度送ります。数秒で結果が出ます。") } else { "送り直す操作はありません。".into() }}))
            }
            "reimport" => {
                self.admin()?;
                let (good, bad) = counts(&self.desk.refresh());
                let tail = if bad > 0 { format!(" 取り込めなかったライン: {bad} 件。") } else { String::new() };
                log::info(NAME, &format!("画面から取り込み: 成功={good} 失敗={bad}"));
                Ok(json!({"ok": true, "imported_lines": good, "failed_lines": bad, "message": format!("{good} ラインを取り込みました。{tail}")}))
            }
            "fs_list" => {
                self.admin()?;
                Ok(browse::list(&self.text("path")))
            }
            "master_frame" => self.master_frame(),
            "master_table" => {
                let page = self.args.get("page").map_or(Some(0), |p| py_int(&py_str(p))).unwrap_or(0);
                let arg = |k: &str, other: &str| self.args.get(k).map_or_else(|| other.to_string(), py_str);
                self.panel("open", &arg("db", ""), json!({"table": arg("table", ""), "page": page, "sort": arg("sort", ""), "dir": arg("dir", "asc")}))
            }
            "master_update" => {
                let (table, column) = (self.text("table"), self.text("column"));
                if table.is_empty() || column.is_empty() {
                    return say(400, "bad_request", "対象が指定されていません", "");
                }
                self.admin()?;
                self.edit("update", &table, self.seen(json!({"column": column, "row_key": self.body["row_key"], "value": self.body["value"]})))
            }
            "master_insert" => {
                let table = self.text("table");
                if table.is_empty() || !self.body["values"].is_object() {
                    return say(400, "bad_request", "対象が指定されていません", "");
                }
                self.admin()?;
                self.edit("insert", &table, json!({"values": self.body["values"]}))
            }
            "master_delete" => {
                let table = self.text("table");
                if table.is_empty() || self.body["row_key"].is_null() {
                    return say(400, "bad_request", "対象が指定されていません", "");
                }
                self.admin()?;
                self.edit("delete", &table, self.seen(json!({"row_key": self.body["row_key"]})))
            }
            other => Err(Stop::Broken(format!("知らない仕事です: {other}"))),
        }
    }

    // ---------------------------------------------------------------- 小さな道具
    fn conf(&self) -> Conf<'_> {
        Conf::load(self.facts)
    }
    /// `str(body.get(名前, ""))`
    fn text(&self, name: &str) -> String {
        self.body.get(name).map_or_else(String::new, py_str)
    }
    fn word(&self, name: &str) -> String {
        strip(&self.text(name)).into()
    }
    /// 画面が見ていた番号と値。送って来なかったものは、無いまま渡す(空だったのとは違う)
    fn seen(&self, mut given: J) -> J {
        for k in ["key", "before"] {
            if let Some(v) = self.body.get(k) {
                given[k] = v.clone();
            }
        }
        given
    }
    fn db(&self, path: &str) -> SharedDb {
        SharedDb { path: path.into(), copies: Default::default(), ..(*self.desk.shared()).clone() }
    }
    fn view_site(&self) -> bool {
        self.desk.mode == VIEW && self.desk.scene().1
    }
    fn view_site_meta(&self) -> Page<String> {
        Ok(self.desk.store.get_meta(VIEW_SITE_META)?)
    }
    /// いまの権限を読み直す
    fn fresh_grant(&self, conf: &Conf) -> Arc<Grant> {
        let grant = Arc::new(grant_for(&self.db(&conf.access()), &self.desk.store, &self.facts.me));
        *lock(&self.office.grant) = grant.clone();
        grant
    }

    // ---------------------------------------------------------------- 管理者パスワード
    /// パスワードか、開いている鍵を確かめる
    fn admin(&self) -> Page<()> {
        let (conf, given) = (self.conf(), self.text("password"));
        if given.is_empty() {
            return if self.office.left(true).is_some() { Ok(()) } else { say(401, "locked", "認証が切れています。管理者パスワードを入れてください", "password") };
        }
        let ok = conf.password_matches(&given).or_else(|why| {
            log::warn(NAME, &why.to_string());
            say(503, "settings_unreadable", why.to_string(), "password")
        })?;
        if !ok {
            log::warn(NAME, "管理者パスワードが違います");
            let hint = if conf.text("admin_password_hash").is_empty() { "(この端末は既定のパスワードのままです。日報・カレンダー・点検表と同じ値です)" }
                else { "(この端末で決めたパスワードか、配布設定のパスワードです。分からなければ配った人に確かめてください)" };
            return say(401, "bad_password", format!("パスワードが違います{hint}"), "password");
        }
        self.office.unlock();
        Ok(())
    }
    fn password_state(&self, conf: &Conf) -> J {
        json!({"has_admin_password": true, "admin_password_custom": !conf.text("admin_password_hash").is_empty()})
    }
    fn change_password(&self) -> Page {
        let new = self.text("new_password");
        if strip(&new).is_empty() {
            return say(400, "bad_password", "新しいパスワードを入れてください", "new_password");
        }
        if new != self.text("new_password_confirm") {
            return say(400, "password_mismatch", "確認用のパスワードが一致しません", "new_password_confirm");
        }
        let mut conf = self.conf();
        let had = !conf.text("admin_password_hash").is_empty();
        let ok = conf.password_matches(&self.text("current_password")).or_else(|why| {
            log::warn(NAME, &format!("管理者パスワードの変更: {why}"));
            say(503, "settings_unreadable", why.to_string(), "current_password")
        })?;
        if !ok {
            log::warn(NAME, "管理者パスワードの変更: 今のパスワードが違います");
            return say(401, "bad_password", "今のパスワードが違います", "current_password");
        }
        conf.set("admin_password_hash", hash_password(&new).into());
        not_writable(conf.save())?;
        self.office.unlock();
        log::info(NAME, &format!("管理者パスワードを変更しました({})", if had { "前もこの端末で決めた値" } else { "前は既定の値" }));
        Ok(json!({"ok": true, "changed": had, "message": "管理者パスワードを変更しました。配った先も同じパスワードにしたいときは、「配布設定」で書き出してください。"}))
    }

    // ---------------------------------------------------------------- 画面に出すもの
    fn state(&self) -> Page {
        let (conf, grant, store, mode) = (self.conf(), self.office.grant(), &self.desk.store, self.desk.mode.as_str());
        let (on, line, app) = (self.view_site(), conf.text("line"), &self.facts.app);
        let modes: Vec<J> = MODES.iter().map(|m| json!({"key": m, "label": mode_name(m), "current": *m == mode, "port": app["ports"][m], "allowed": grant.allows(m)})).collect();
        let allowed = grant.allows(SITE);
        let why = if allowed { "この端末には現場モード(mode:field)の権限があるので、パスワードは要りません。".into() } else {
            format!("この端末には現場モード(mode:field)の権限がありません。ラインを選ぶと管理者パスワードを訊きます(パスワードなしで選べるようにするには: {})", grant.how_to_allow(SITE))
        };
        let names: Vec<J> = line_names::DEFINITIONS.iter().map(|d| json!({"official": d.official, "code": d.code, "supported": line_names::supported(d)})).collect();
        let failures: Vec<J> = store.sync_failures()?.iter().map(|f| json!({"line": f["line"], "mgmt_no": f["mgmt_no"], "error": f["sync_error"]})).collect();
        let shared = conf.shared();
        let head = json!({
            "mode": mode, "mode_label": mode_name(mode), "modes": modes, "access": self.access(&grant), "view_site": on, "view_site_allowed": allowed, "view_site_gate": {"allowed": allowed, "why": why},
            "view_site_line": if on { self.desk.scene().0 } else { String::new() }, "line_names": names, "history": self.history(&conf, false), "csv_dir": conf.csv_dir(),
            "mistake_minutes": conf.get("mistake_minutes"), "csv_dir_configured": conf.has("csv_dir"), "places": self.places(&conf), "line": line, "line_label": conf.line_label(),
            "lines": LINE_MASTER.iter().map(|l| json!({"code": l.code, "label": l.display_name, "current": l.code == line})).collect::<Vec<_>>(),
            "shared_db_path": shared, "shared_db_configured": conf.has("shared_db_path"), "sqlite_path": store.path, "config_path": conf.path,
        });
        let tail = json!({
            "app_id": app["app_id"], "version": app["version"], "version_label": app["version_label"], "version_problem": app["version_problem"], "app_config_path": app["path"], "app_config_error": app["error"],
            "local_root": self.facts.local, "monitor_level": app["level"], "config_unreadable": conf.unreadable, "imported_lines": store.imported_lines()?, "pending": store.pending_count()?,
            "pending_items": store.pending_details()?.iter().map(pending_row).collect::<Vec<_>>(), "shared_db_size": std::fs::metadata(&shared).ok().filter(|m| m.is_file()).map_or(0, |m| m.len()),
            "shared_db_copies": self.desk.shared().copies.load(Ordering::Relaxed), "started_at": self.facts.started_at, "failures": failures, "distribution": site::summary(self.facts),
            "behavior": {"import_interval_sec": conf.get("import_interval_sec"), "export_interval_sec": conf.get("export_interval_sec"), "auto_print": conf.get("auto_print")},
        });
        Ok(join(join(join(head, tail), self.password_state(&conf)), self.office.lock_state()))
    }
    fn access(&self, grant: &Grant) -> J {
        let conf = self.conf();
        json!({"path": conf.access(), "configured": conf.has("access_db_path"), "default_path": conf.access_beside(), "table": TABLE_NAME, "grant": grant.json(), "problems": []})
    }
    fn history(&self, conf: &Conf, look: bool) -> J {
        let path = conf.history();
        let mut out = json!({"path": path, "configured": conf.has("history_db_path"), "default_path": conf.history_beside()});
        if look {
            let (db, problem) = (self.db(&path), history_problem(&path));
            let count = || db.select(&format!("SELECT COUNT(*) AS n FROM [{HISTORY}]"), &[]).ok().and_then(|r| r.first().and_then(|r| py_int(&r.get("n").py_str())));
            out["exists"] = db.exists().into();
            out["rows"] = if db.exists() && problem.is_empty() { json!(count()) } else { J::Null };
            out["problem"] = problem.into();
        }
        out
    }
    fn places(&self, conf: &Conf) -> J {
        let local = |name: &str| self.facts.local_dir(name);
        let app = self.facts.app["path"].as_str().unwrap_or("");
        json!({
            "shared": [item("看板マスタ(共有DB)", &conf.shared(), "看板・発注/発送の状態・看板コメント・開いている端末(Form状態管理)", false), item("看板履歴", &conf.history(), "看板を出した・発送した・届いた記録(看板集計はここを読む)", false),
                       item("梱包資材マスタ", &conf.access(), "アクセス権限(誰がどのモードを使えるか)。python-web-tools と共有", false)],
            "local": [item("設定ファイル", &conf.path, "接続先・看板履歴/アクセス権限/CSV の置き場所・取り込み/書き戻し間隔・自動印刷・管理者パスワード(ハッシュ)・担当ライン", false),
                      item("手元の SQLite", &self.desk.store.path, "看板の写し・まだ送れていない操作・この端末のモード・送る前の看板履歴とコメント・アクセス権限の控え(届かないときに使う)", false),
                      item("CSV の書き出し先", &conf.csv_dir(), "看板集計・看板履歴の CSV", true),
                      item("ログ・記録", &conf.log_dir(), "この中の kanban フォルダに kanban_DebugLog_…txt(動作のログ)と kanban_記録_…jsonl(エラー・断った操作・直前の操作。設定の「記録」タブで見る。前の版の KanbanSystem フォルダの分も読む)。共有フォルダを指定すれば全端末の分を 1 か所に集められる", true),
                      item("控え", &local("backup"), "中身を入れ替える前の共有DBの控え", true), item("共有DBの写し", &local("cache"), "読むときに手元へ写したもの(消してもまた写す)", true),
                      item("起動の印", &local("runtime"), "いま動いているモードとポート(閉じると消える)", true)],
            "app": [item("アプリ設定", app, "アプリID・版・ポート", false), item("配布設定", &self.facts.dist, "配った先が起動時に読む設定", true)],
        })
    }

    // ---------------------------------------------------------------- 値だけの設定
    fn set_mistake_minutes(&self) -> Page {
        let Some(minutes) = py_int(&self.word("minutes")) else {
            return say(400, "bad_value", "分は 0 以上の整数で入れてください", "minutes");
        };
        if !(0..=1440).contains(&minutes) {
            return say(400, "bad_value", "分は 0〜1440 で入れてください", "minutes");
        }
        self.admin()?;
        let mut conf = self.conf();
        conf.set("mistake_minutes", minutes.into());
        not_writable(conf.save())?;
        log::info(NAME, &format!("押し間違いとみなす時間を {minutes} 分にしました"));
        let message = if minutes > 0 { format!("押し間違いとみなす時間を {minutes} 分にしました(過去の分も数え直します)。") } else { "時間では押し間違いを除かないようにしました。".into() };
        Ok(json!({"ok": true, "minutes": minutes, "message": message}))
    }
    fn save_behavior(&self) -> Page {
        let raw = Some(&self.body["values"]).filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!({}));
        let mut values = json!({});
        for (key, label) in [("import_interval_sec", "取り込み間隔(秒)"), ("export_interval_sec", "書き戻し間隔(秒)")] {
            let text = raw.get(key).map_or_else(String::new, py_str);
            if strip(&text).is_empty() {
                return say(400, "bad_value", format!("「{label}」を入れてください"), key);
            }
            let Some(number) = py_int(strip(&text)) else {
                return say(400, "bad_value", format!("「{label}」は数字で入れてください"), key);
            };
            if !(0..=86400).contains(&number) {
                return say(400, "bad_value", format!("「{label}」は 0〜86400 で入れてください"), key);
            }
            values[key] = number.into();
        }
        values["auto_print"] = truthy(&raw["auto_print"]).into();
        self.admin()?;
        let mut conf = self.conf();
        for (k, v) in values.as_object().into_iter().flatten() {
            conf.set(k, v.clone());
        }
        not_writable(conf.save())?;
        log::info(NAME, &format!("動作の設定を保存しました: {}", py_repr(&values)));
        Ok(json!({"ok": true, "message": "保存しました。取り込み・書き戻しの間隔は、次にアプリを開いたときから効きます。"}))
    }
    fn set_csv_dir(&self) -> Page {
        let path = self.word("path");
        self.admin()?;
        folder_is_writable(&path)?;
        let mut conf = self.conf();
        conf.set("csv_dir", path.clone().into());
        not_writable(conf.save())?;
        log::info(NAME, &format!("CSV の書き出し先を変えました: {}", or_usual(&path)));
        let at = conf.csv_dir();
        Ok(json!({"ok": true, "path": at, "configured": !path.is_empty(), "message": format!("CSV の書き出し先を{}: {at}", moved(&path))}))
    }

    /// 記録の置き場所。書き先を切り替えるのは、記録を書いている Python
    fn set_log_dir(&self) -> Page {
        let path = self.word("path");
        self.admin()?;
        folder_is_writable(&path)?;
        let mut conf = self.conf();
        let before = conf.log_dir();
        conf.set("log_dir", path.clone().into());
        not_writable(conf.save())?;
        Ok(json!({"before": before, "path": path}))
    }

    // ---------------------------------------------------------------- 配布設定
    fn distribution(&self, done: site::Outcome) -> Page {
        let now = site::summary(self.facts);
        if !done.ok {
            let status = if ["failed", "verify_failed"].contains(&done.reason) { 500 } else { 400 };
            return Err(Stop::Say(status, join(err(done.reason, &done.message, ""), json!({"checks": done.checks, "distribution": now}))));
        }
        Ok(json!({"ok": true, "message": done.message, "applied": done.applied, "kept": done.kept, "checks": done.checks, "distribution": now}))
    }
    fn reapply(&self) -> Page {
        self.admin()?;
        let before = self.conf().shared();
        let mut done = site::reapply(self.facts, self.desk.store.now());
        if done.ok {
            let conf = self.conf();
            if conf.shared() != before {
                self.desk.reconnect(&conf.shared(), &self.conf().history());
                done.message += " 新しい接続先に繋ぎ直して取り込みました。";
            }
            done.message += " 取り込み・書き戻しの間隔は次にアプリを開いたときから効きます。";
        }
        self.distribution(done)
    }

    // ---------------------------------------------------------------- 表の中身を入れ替える
    fn plan(&self, path: &str) -> Page {
        self.panel("plan", "", json!({"file": path}))
    }
    fn table_refresh(&self) -> Page {
        self.admin()?;
        let Some(tables) = self.body["tables"].as_array() else {
            return say(400, "bad_tables", "入れ替える表の指定が正しくありません", "");
        };
        let (conf, path) = (self.conf(), self.text("path"));
        if let Some(why) = refresh::stale(&self.body["plan"], &path) {
            return say(409, "plan_mismatch", why, "");
        }
        let tables: Vec<String> = tables.iter().map(py_str).collect();
        let shared = self.db(&conf.shared());
        let done = refresh::refresh(&path, &shared, &tables, Path::new(&self.facts.local_dir("backup")))?;
        let reimported = if done.tables.is_empty() { String::new() } else {
            let imported = self.desk.refresh();
            let missed: Vec<String> = done.tables.iter().filter_map(|(name, _, _)| Some(format!("{name}({})", not_imported(&imported, name)?))).collect();
            if missed.is_empty() { "この端末は取り込み直しました。ほかの端末には次の取り込み(30 秒ほど)で届きます。".into() }
                else { format!("入れ替えは済みましたが、この端末へはまだ取り込めていません: {}。看板画面は次の取り込みで変わります。", missed.join("、")) }
        };
        let mut out = done.json();
        out.as_object_mut().map(|o| o.remove("reason"));
        out["reimported"] = reimported.into();
        out["plan"] = refresh::plan(&path, &shared)?;
        if done.ok {
            return Ok(out);
        }
        out["error"] = json!({"code": done.reason, "message": done.message});
        Err(Stop::Say(if ["nothing", "no_file", "same_file"].contains(&done.reason) { 400 } else { 422 }, out))
    }

    // ---------------------------------------------------------------- モードと担当ライン
    fn no_permission(&self, grant: &Grant, mode: &str, extra: &str) -> J {
        let tail = if grant.reason.is_empty() { String::new() } else { format!("\n({})", grant.reason) };
        let mut out = err("no_permission", &format!("この端末({})には{}の権限がありません。{extra}{}{tail}", grant.me.label(), mode_name(mode), grant.how_to_allow(mode)), "");
        out["access"] = self.access(grant);
        out
    }
    fn set_mode(&self) -> Page {
        let mode = self.word("mode");
        if !MODES.contains(&mode.as_str()) {
            return say(400, "bad_mode", "そのモードは選べません", "mode");
        }
        let grant = self.fresh_grant(&self.conf());
        if !grant.allows(&mode) {
            log::info(NAME, &format!("モードを変えませんでした(権限なし): {} {mode}", grant.me.label()));
            return Err(Stop::Say(403, self.no_permission(&grant, &mode, "")));
        }
        let (store, now) = (&self.desk.store, &self.desk.mode);
        if mode == *now && store.get_meta(MODE_META)? == mode {
            return Ok(json!({"ok": true, "changed": false, "mode": mode}));
        }
        store.set_meta(MODE_META, &mode)?;
        let label = mode_name(&mode);
        log::info(NAME, &format!("次に開いたときのモードを {mode} にしました(いまは {now} のまま動いています / {})", grant.me.label()));
        Ok(json!({"ok": true, "changed": true, "mode": mode, "label": label, "running_mode": now, "message": format!("次にアプリを開いたときから{label}になります。")}))
    }

    /// 表のラインと違うラインにしたときの、ひとこと
    fn later(&self, grant: &Grant, line: &str) -> String {
        if line.is_empty() || grant.line.is_empty() || grant.line == line {
            return String::new();
        }
        format!("次に起動すると、アクセス権限の表のライン「{}」に戻ります。変えたままにするには、マスタ管理でアクセス権限を書き換えてください。", display_name(&grant.line))
    }
    /// 担当ラインを変える。(取り込めたか, ひとこと)
    fn switch_line(&self, line: &str, how: &str, import: bool) -> Page<(bool, String)> {
        let mut conf = self.conf();
        conf.set("line", line.into());
        conf.save()?;
        let on = self.desk.scene().1;
        self.desk.set_scene(line, on);
        self.desk.name_as(&registered_line(&self.desk.mode, line, self.view_site()), true);
        log::info(NAME, &format!("担当ラインを変更しました({how}): {line}"));
        if !import {
            return Ok((false, String::new()));
        }
        let done = self.desk.refresh();
        let bad = done.failed().find(|r| r.line == line).map(|r| r.problem.clone());
        Ok((bad.is_none(), match bad {
            None => String::new(),
            Some(why) if why == TABLE_MISSING => format!("共有DBに {} がありません。担当ライン「{}」が合っているかを確かめてください。", table_name_for(line), display_name(line)),
            Some(why) => format!("担当ライン「{}」の看板を取り込めませんでした: {why}", display_name(line)),
        }))
    }
    fn set_line(&self) -> Page {
        if self.desk.mode != SITE && !self.view_site() {
            return say(403, "wrong_mode", "担当ラインは現場モード(倉庫参照で現場を併用しているときも)でのみ変更できます", "");
        }
        let line = self.word("line");
        if !is_line(&line) {
            return say(400, "bad_line", "そのラインは登録されていません", "line");
        }
        self.admin()?;
        let (imported, note) = self.switch_line(&line, "管理者パスワードで", true)?;
        Ok(json!({"ok": true, "line": line, "label": display_name(&line), "imported": imported, "import_note": note, "note": self.later(&self.office.grant(), &line)}))
    }
    /// 倉庫参照で現場を併用する・やめるのを、その場で効かせる
    fn apply_view_site(&self, on: bool) {
        let line = self.desk.scene().0;
        if on {
            self.desk.help_site();
            let db = self.db(&self.office.access_at_start);
            if !db.exists() {
                log::info(START, &format!("梱包資材マスタが見つからないので、アクセス権限の表は作りません: {}", db.path));
            } else {
                match ensure_table(&db) {
                    Ok((_, text)) if text.is_empty() => {}
                    Ok((true, text)) => log::info(START, &format!("アクセス権限: {text}")),
                    Ok((false, text)) => log::warn(START, &format!("アクセス権限: {text}")),
                    Err(why) => log::error(START, &format!("アクセス権限の表を用意できませんでした\n{why}")),
                }
            }
        }
        self.desk.name_as(&registered_line(&self.desk.mode, &line, on), false);
        self.desk.refresh();
    }
    fn set_view_site(&self) -> Page {
        if self.desk.mode != VIEW {
            return say(403, "wrong_mode", "現場との併用は、倉庫参照モードのときだけ選べます", "");
        }
        let (store, line) = (&self.desk.store, self.desk.scene().0);
        let (on, mut wanted) = if let Some(asked) = self.body.get("line") {
            let wanted = if truthy(asked) { strip(&py_str(asked)).to_string() } else { String::new() };
            if !wanted.is_empty() && !is_line(&wanted) {
                return say(400, "bad_line", "そのラインは登録されていません", "line");
            }
            (!wanted.is_empty(), wanted)
        } else {
            let on = self.body["on"] == true || ["1", "true"].contains(&self.word("on").to_lowercase().as_str());
            (on, if on { line.clone() } else { String::new() })
        };
        if !on {
            if !self.view_site() && self.view_site_meta()?.is_empty() {
                return Ok(json!({"ok": true, "changed": false, "on": false, "line": ""}));
            }
            store.set_meta(VIEW_SITE_META, "")?;
            self.desk.set_scene(&line, false);
            self.apply_view_site(false);
            log::info(NAME, "倉庫参照で現場を併用しません(担当ラインなし)");
            return Ok(json!({"ok": true, "changed": true, "on": false, "line": "", "message": "担当ラインを「なし」にしました。倉庫参照(見るだけ)に戻りました。"}));
        }
        let grant = self.fresh_grant(&self.conf());
        let (allowed, turning_on) = (grant.allows(SITE), !self.view_site());
        if !turning_on && wanted == line && (allowed || self.view_site_meta()? == BY_ADMIN) {
            return Ok(json!({"ok": true, "changed": false, "on": true, "line": line}));
        }
        if !allowed {
            if self.text("password").is_empty() && self.office.left(false).is_none() {
                log::info(NAME, &format!("担当ラインを断りました(権限なし・パスワードなし): {}", grant.me.label()));
                let mut out = self.no_permission(&grant, SITE, "管理者パスワードを入れれば担当ラインを決められます。");
                out["password"] = true.into();
                return Err(Stop::Say(403, out));
            }
            self.admin()?;
        }
        store.set_meta(VIEW_SITE_META, if allowed { "1" } else { BY_ADMIN })?;
        self.desk.set_scene(&line, true);
        let how = if allowed { "現場モードの権限で" } else { "管理者パスワードで" };
        let (mut imported, mut import_note) = (false, String::new());
        if wanted.is_empty() {
            wanted = grant.line_at_startup().into();
            if !wanted.is_empty() {
                self.switch_line(&wanted, "アクセス権限の表から", !turning_on)?;
                mark_line_applied(store, &wanted);
            }
        } else if wanted != line {
            (imported, import_note) = self.switch_line(&wanted, how, !turning_on)?;
        }
        if turning_on {
            self.apply_view_site(true);
        }
        let (line, label) = (wanted.as_str(), display_name(&wanted));
        log::info(NAME, &format!("倉庫参照で現場を併用します(担当ライン {}。{how})", if line.is_empty() { "未設定" } else { line }));
        let mut message = if line.is_empty() { "現場との併用にしました。担当ラインを選んでください。".into() }
            else { format!("担当ラインを「{label}」にしました。このラインの看板だけ現場の操作ができます(ほかのラインは見るだけ)。") };
        let later = self.later(&grant, line);
        for note in [&import_note, &later] {
            if !note.is_empty() {
                message += &format!("\n{note}");
            }
        }
        Ok(json!({"ok": true, "changed": true, "on": true, "line": line, "label": label, "by_admin": !allowed, "imported": imported, "import_note": import_note, "note": later, "message": message}))
    }

    // ---------------------------------------------------------------- アクセス権限
    fn access_state(&self) -> Page {
        let conf = self.conf();
        let db = self.db(&conf.access());
        let grant = self.fresh_grant(&conf);
        let mut out = self.access(&grant);
        out["line_applied"] = self.line_from_access(&grant)?.into();
        out["current_line"] = self.desk.scene().0.into();
        out["table_exists"] = false.into();
        out["rows"] = 0.into();
        let mut problem = path_problem(&db.path).unwrap_or_default();
        if problem.is_empty() {
            match read_rules(&db)? {
                Ok((rules, there)) => {
                    out["table_exists"] = there.into();
                    out["rows"] = rules.len().into();
                    out["problems"] = access::problems(&rules, &self.facts.me).into();
                }
                Err(why) => problem = why,
            }
        }
        out["path_problem"] = problem.into();
        Ok(out)
    }
    /// 表のラインが前に当てたものから変わっていれば、担当ラインにする
    fn line_from_access(&self, grant: &Grant) -> Page<String> {
        let code = grant.line_to_apply(&self.desk.store);
        if code.is_empty() || (self.desk.mode != SITE && !self.view_site()) {
            return Ok(String::new());
        }
        if self.desk.scene().0 != code {
            self.switch_line(&code, "アクセス権限の表から", true)?;
        }
        mark_line_applied(&self.desk.store, &code);
        Ok(format!("アクセス権限の表から、担当ラインを「{}」にしました。", display_name(&code)))
    }
    fn set_access_path(&self) -> Page {
        let path = self.word("path");
        self.admin()?;
        let mut conf = self.conf();
        let target = if path.is_empty() { conf.access_beside() } else { path.clone() };
        let bad = path_problem(&target);
        if let Some(why) = bad.as_ref().filter(|_| !path.is_empty()) {
            return say(400, "unreachable_path", why, "path");
        }
        conf.set("access_db_path", path.clone().into());
        not_writable(conf.save())?;
        log::info(NAME, &format!("アクセス権限の置き場所を変えました: {}", or_usual(&path)));
        let mut message = format!("アクセス権限の置き場所を{}: {target}。", moved(&path));
        message += &match bad {
            Some(why) => format!(" ただし、いまは使えません: {why}"),
            None => match ensure_table(&self.db(&self.conf().access()))? {
                (_, text) if text.is_empty() => text,
                (true, text) => format!(" {text}。"),
                (false, text) => format!(" ただし: {text}"),
            },
        };
        let grant = self.fresh_grant(&conf);
        Ok(json!({"ok": true, "path": target, "configured": !path.is_empty(), "message": message, "access": self.access(&grant)}))
    }

    // ---------------------------------------------------------------- 看板履歴・接続先
    fn set_history_path(&self) -> Page {
        let path = self.word("path");
        self.admin()?;
        let mut conf = self.conf();
        let target = if path.is_empty() { conf.history_beside() } else { path.clone() };
        let bad = history_problem(&target);
        if !bad.is_empty() {
            return say(400, "bad_path", bad, "path");
        }
        let (existed, before) = (Path::new(&target).exists(), conf.history());
        conf.set("history_db_path", path.clone().into());
        not_writable(conf.save())?;
        log::info(NAME, &format!("看板履歴の置き場所を変えました: {}", or_usual(&path)));
        self.desk.change_history(&target);
        let (mut copied, mut note) = (0, String::new());
        if source_key(&before) != source_key(&target) && Path::new(&before).is_file() && Path::new(&target).is_file() {
            match sync::copy_history(&self.db(&before), &self.db(&target)) {
                Ok(n) => copied = n,
                Err(why) => {
                    log::error(NAME, &format!("前の看板履歴を写せませんでした\n{why}"));
                    note = format!(" 前の場所の記録を写せませんでした: {why}");
                }
            }
        }
        let message = format!("看板履歴の置き場所を{}: {target}。{}{} ほかの端末も同じ場所にするときは、配布設定で配るか、各端末で同じ場所を指定してください。{note}", moved(&path), if existed { "" } else { " ファイルを作りました。" },
                              if copied > 0 { format!(" 前の場所({before})の記録を {copied} 件写しました(前のファイルは残してあります)。") } else { String::new() });
        Ok(join(json!({"ok": true, "message": message}), self.history(&conf, true)))
    }
    fn set_shared_path(&self) -> Page {
        let path = self.word("path");
        if path.is_empty() {
            return say(400, "bad_path", "パスが空です", "path");
        }
        self.admin()?;
        let mut conf = self.conf();
        let (bad, now) = (shared_problem(&path), conf.text("shared_db_path"));
        if conf.has("shared_db_path") && source_key(&now) == source_key(&path) {
            let tail = if bad.is_empty() { String::new() } else { format!("\nただし、いまは届きません: {bad}") };
            return Ok(json!({"ok": true, "changed": false, "path": now, "problem": bad, "message": format!("いまの接続先と同じ場所です。変わっていません。{tail}")}));
        }
        if !bad.is_empty() {
            log::info(NAME, &format!("接続先を変えませんでした: {path} ({bad})"));
            return say(400, "unreachable_path", bad, "path");
        }
        conf.set("shared_db_path", path.clone().into());
        conf.save()?;
        log::info(NAME, &format!("接続先を変更しました: {path}"));
        let (good, failed) = counts(&self.desk.reconnect(&path, &self.conf().history()));
        let tail = if failed > 0 { format!(" 取り込めなかったライン: {failed} 件。") } else { String::new() };
        Ok(json!({"ok": true, "changed": true, "path": path, "reconnected": true, "imported_lines": good, "failed_lines": failed, "message": format!("接続先を変えて取り込みました({good} ライン)。{tail}")}))
    }

    // ---------------------------------------------------------------- 送れない操作
    fn discard_failed(&self) -> Page {
        self.admin()?;
        let rows = self.desk.store.discard_failed()?;
        if rows.is_empty() {
            return Ok(json!({"ok": true, "discarded": [], "message": "捨てる操作はありませんでした。"}));
        }
        let done = self.desk.refresh();
        let unread = if done.lines.is_empty() { "取り込みが途中で止まりました。記録を見てください".into() } else {
            done.failed().filter(|r| rows.iter().any(|x| x["line"] == r.line.as_str()) && r.problem != TABLE_MISSING).map(|r| format!("{}: {}", r.table, r.problem)).collect::<Vec<_>>().join(" / ")
        };
        let note = if unread.is_empty() { " 共有DBから取り込み直しました(共有DBにある看板は共有DBの状態に、無い看板は手元からも消えました)。".into() } else {
            log::warn(NAME, &format!("送れない操作を捨てたあと、共有DBを読めず取り込み直せませんでした: {unread}"));
            format!(" ただし共有DBを読めなかったので、まだ取り込み直せていません({unread})。画面の看板は、次に取り込めたときに共有DBの状態に戻ります。")
        };
        log::info(NAME, &format!("送れない操作を捨てました: {} 件", rows.len()));
        let gone: Vec<J> = rows.iter().map(|r| json!({"line": r["line"], "mgmt_no": r["mgmt_no"], "error": r["sync_error"]})).collect();
        Ok(json!({"ok": true, "discarded": gone, "message": format!("送れない操作を {} 件 捨てました。{note}", rows.len())}))
    }

    // ---------------------------------------------------------------- マスタ管理
    fn panel(&self, what: &str, which: &str, extra: J) -> Page {
        let (conf, access) = (self.conf(), which == ACCESS);
        let given = json!({"path": if access { conf.access() } else { conf.shared() }, "access": access, "configured": conf.has("shared_db_path") || (access && conf.has("access_db_path")),
                           "login": self.facts.me.login, "pc": self.facts.me.pc});
        Ok(panel::ask(what, &join(given, extra), &self.desk.shared(), |line, number| Ok(self.desk.store.has_unsent(line, number)?))?)
    }
    fn master_frame(&self) -> Page {
        let mut out = self.panel("frame", "", json!({}))?;
        out["extra"] = json!([match self.panel("entry", ACCESS, json!({})) {
            Err(Stop::Broken(why)) => {
                log::error(NAME, &format!("アクセス権限の表を確かめられませんでした\n{why}"));
                json!({"db": ACCESS, "name": TABLE_NAME, "label": format!("{TABLE_NAME}(梱包資材マスタ)"), "available": false, "why": format!("確かめられませんでした: {why}"), "path": ""})
            }
            other => other?,
        }]);
        Ok(out)
    }
    /// 直す・足す・消す。書けたら、この端末にも取り込む
    fn edit(&self, what: &str, table: &str, extra: J) -> Page {
        let which = self.text("db");
        let done = self.panel(what, &which, join(json!({"table": table}), extra))?;
        let (ok, line) = (done["ok"] == true, table.strip_prefix(TABLE_PREFIX));
        if let (true, "delete", true, Some(line), Some(number)) = (ok, what, which != ACCESS, line, done["key"].as_str().filter(|k| !k.is_empty())) {
            // その看板のやり取りを片付ける(同じ番号で足し直したときに、出てこないように)
            match self.desk.store.close_comments(line, number) {
                Ok(()) => self.desk.changed(),
                Err(e) => log::error(NAME, &format!("消した看板のコメントを片付けられませんでした\n{}", String::from(e))),
            }
        }
        let mut message = done["message"].as_str().unwrap_or("").to_string();
        if !ok {
            let reason = done["reason"].as_str().unwrap_or("");
            return say(match reason { "not_found" | "in_use" => 409, "unreachable" => 503, _ => 400 }, reason, message, "");
        }
        if which == ACCESS {
            return self.access_edited(&message);
        }
        let own = self.desk.scene().0;
        let elsewhere = self.desk.mode == SITE && table != table_name_for(&own);
        match not_imported(&self.desk.refresh(), table) {
            Some(why) => {
                log::warn(NAME, &format!("マスタを書いたあと、{table} を手元へ取り込めませんでした: {why}"));
                message += &format!(" ただし、この端末へはまだ取り込めていません({why})。看板画面は次の取り込みで変わります。");
            }
            None if elsewhere => {}
            None => message += match what { "insert" => " 看板画面にもすぐ出ます。", "update" => " 看板画面にもすぐ反映されます。", _ => " 看板画面からも消えます。" },
        }
        if elsewhere {
            message += &format!(" ※この端末の担当ラインは「{}」なので、{table} の看板はこの端末の看板画面には出ません(その担当ラインの端末で反映されます)。", if own.is_empty() { "未設定" } else { display_name(&own) });
        }
        Ok(join(json!({"ok": true, "message": message}), written(&self.conf().shared())))
    }
    fn access_edited(&self, message: &str) -> Page {
        let conf = self.conf();
        let (grant, running) = (self.fresh_grant(&conf), self.desk.mode.as_str());
        let labels = Some(grant.labels().join("・")).filter(|t| !t.is_empty()).unwrap_or_else(|| "なし".into());
        let mut message = format!("{message} この端末({})で使えるモード: {labels}(倉庫参照はいつでも使えます)。モードの切り替えには、すぐ効きます。", grant.me.label());
        if !grant.allows(running) {
            message += &format!(" ※いま動いている{}の権限はなくなりました。次に開いたときは{}で開きます。", mode_name(running), mode_name(grant.startup_mode(running)));
        }
        Ok(join(json!({"ok": true, "message": message, "access": self.access(&grant)}), written(&conf.access())))
    }
}

/// 空(既定に戻す)か、書けるフォルダか
fn folder_is_writable(path: &str) -> Page<()> {
    if path.is_empty() {
        return Ok(());
    }
    let folder = Path::new(path);
    if !folder.is_dir() {
        return say(400, "bad_path", format!("フォルダが見つかりません: {path}"), "path");
    }
    let probe = folder.join(format!(".kanban_write_test_{}", std::process::id()));
    std::fs::write(&probe, "").and_then(|()| std::fs::remove_file(&probe)).or_else(|e| say(400, "bad_path", format!("そのフォルダに書けません: {path}({})", crate::pyos::open_text(&e, &probe)), "path"))
}

/// 送っていない操作1件
fn pending_row(row: &J) -> J {
    let mut what: Vec<&str> = Vec::new();
    for column in row["dirty_columns"].as_str().unwrap_or("").split(',').filter(|c| !c.is_empty()) {
        let label = match column {
            "want" | "unwant" | "ordered_at" => "発注",
            "shipped" | "confirmed_at" => "発送",
            "hold" | "hold_at" => "注文中",
            other => other,
        };
        if !what.contains(&label) {
            what.push(label);
        }
    }
    let attempts = row["sync_attempts"].as_i64().unwrap_or(0);
    json!({"line": display_name(row["line"].as_str().unwrap_or("")), "mgmt_no": row["mgmt_no"], "material": row["material"], "size": row["size"], "what": if what.is_empty() { "すべて".into() } else { what.join(" / ") },
           "at": row["updated_at"], "attempts": attempts, "error": row["sync_error"], "given_up": attempts >= MAX_SYNC_ATTEMPTS})
}

fn counts(done: &Imported) -> (usize, usize) {
    let bad = done.failed().count();
    (done.lines.len() - bad, bad)
}
/// 直した表を手元へ取り込めていなければ、そのわけ
fn not_imported(done: &Imported, table: &str) -> Option<String> {
    if !is_kanban_table(table) {
        return None;
    }
    if done.lines.is_empty() {
        return Some("取り込みが途中で止まりました。記録を見てください".into());
    }
    done.failed().find(|r| table_name_for(&r.line) == table).map(|r| r.problem.clone())
}
/// 書いた先と、いつのファイルか
fn written(path: &str) -> J {
    json!({"written": path, "written_at": std::fs::metadata(path).and_then(|m| m.modified()).map_or_else(|_| String::new(), file_time)})
}

/// 接続先(共有DB)にしてよいか。だめなら、そのわけ
fn shared_problem(path: &str) -> String {
    let target = Path::new(path);
    match std::fs::metadata(target) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return format!("ファイルではありません: {path}"),
        Err(e) if pyos::is_missing(&e) => return format!("その場所が見つかりません: {path}\n綴りを確かめるか、「参照...」から選んでください。"),
        Err(e) => return format!("その場所を確かめられません: {path}({})", error_text(&e, target)),
    }
    if !is_usable(target) {
        return format!("SQLite として開けません: {path}\n変換前の .accdb を指していないか確かめてください(1.2.1)。");
    }
    match kanban_tables_in(target) {
        Err(why) => format!("中の表を確かめられません: {path}({why})"),
        Ok((kanban, others)) if kanban.is_empty() => not_kanban_reason(path, &others),
        Ok(_) => String::new(),
    }
}

/// 看板履歴の置き場所にしてよいか。だめなら、そのわけ
fn history_problem(path: &str) -> String {
    let text = strip(path);
    if text.is_empty() {
        return "場所が空です。".into();
    }
    let text = path_text(text);
    let target = Path::new(&text);
    match std::fs::metadata(target) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return format!("ファイルではありません: {text}"),
        Err(e) if pyos::is_missing(&e) => {
            let up = parent_text(&text);
            if !Path::new(&up).is_dir() {
                return format!("フォルダが見つかりません: {up}");
            }
            let ok = [".sqlite3", ".sqlite", ".db"].contains(&suffix(&file_name(target)).to_lowercase().as_str());
            return if ok { String::new() } else { format!("sqlite3 のファイル名にしてください(例: 看板履歴.sqlite3): {text}") };
        }
        Err(e) => return format!("その場所を確かめられません: {text}({})", error_text(&e, target)),
    }
    if !is_usable(target) {
        return format!("sqlite3 として開けません: {text}");
    }
    let (kanban, others) = match kanban_tables_in(target) {
        Ok(found) => found,
        Err(why) => return format!("中の表を確かめられません: {text}({why})"),
    };
    if !kanban.is_empty() {
        return format!("看板マスタ(看板_LVC などがあるファイル)です: {text}\n看板履歴は別のファイル(看板履歴.sqlite3)に置きます。");
    }
    let extra: Vec<String> = others.into_iter().filter(|n| n != HISTORY).collect();
    if extra.is_empty() {
        return String::new();
    }
    let shown = extra[..extra.len().min(5)].join("、") + if extra.len() > 5 { " …" } else { "" };
    format!("看板履歴のほかに表が入っているファイルです(梱包資材マスタなど、別のツールのファイルではありませんか): {text}(入っている表: {shown})")
}
