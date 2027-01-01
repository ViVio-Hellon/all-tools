//! カレンダー(`tools/calendar`)の業務の Rust 版。台帳の 暦1(印刷)・暦2(休み・連絡・履歴・同期)・暦3(設定・マスタ)。
//!
//! 手元DB・設定ファイルと、共有への書き込みの持ち主はここ(ログファイルだけは Python が書く)

pub mod access;
pub mod admin;
pub mod browse;
pub mod deletes;
pub mod entry;
pub mod holiday;
pub mod importer;
pub mod local;
#[cfg(test)]
mod lost_reply;
pub mod master;
pub mod notices;
pub mod outbox;
pub mod panel;
pub mod print;
pub mod records;
pub mod rules;
pub mod screens;
pub mod site;
pub mod sources;
pub mod store;
pub mod sync;
pub mod terminals;
pub mod view_rights;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Days, NaiveDate, NaiveDateTime};
use rusqlite::Connection;
use serde_json::{json, Value as J};

use entry::{refuse, Answer, Body, Seen};
use local::{Host, Local, Silent};
use screens::{Choices, Eyes};
use sources::Places;
use sync::Service;

use crate::connection::connect_readonly;
use crate::pyjson::py_str;
use crate::pynum::py_int;
use crate::sqlite_toolkit::error_text;

/// 共有へ送っていないものの数。削除は、履歴と予約の多いほうで数える
pub fn total_pending(conn: &Connection) -> store::Sql<i64> {
    let history = outbox::unsent(conn, &outbox::HISTORY)?;
    Ok(outbox::unsent(conn, &outbox::REST)? + deletes::pending_count(conn)?.max(history))
}

/// 設定画面と配布設定に要る、決まったこと
#[derive(Clone, Default)]
pub struct Facts {
    pub version: String,
    pub display_name: String,
    /// 設定画面の「直したほうがよいところ」に、いつも出すもの(版の書き方など)
    pub problems: Vec<String>,
    pub app_root: String,
    pub data_home: String,
    pub settings_file: String,
    pub sqlite_file: String,
    pub backup: String,
    pub logs: String,
    pub local_root: String,
    pub config_file: String,
    /// カレンダーだけの配布設定の置き場所と、一式の中での案内(単体なら空)
    pub dist: PathBuf,
    pub dist_where: String,
    /// 日報複合ツールがまとめた配布設定
    pub dist_whole: Option<PathBuf>,
    /// 管理者パスワードの既定(値はここに書かない)と、環境変数で決めたものか
    pub admin: String,
    pub admin_given: bool,
}

/// 始めるときに Python から受け取るもの
#[derive(Clone, Default)]
pub struct Boot {
    /// 手元の `data` フォルダ。**先にあるほうを使う**(Store 版の Python は、書いたものを別の所へ振り替える)
    pub homes: Vec<PathBuf>,
    /// 書き換える前の控えを置く所(`homes` と同じ並び)
    pub backups: Vec<PathBuf>,
    pub places: Places,
    pub login: String,
    pub pc: String,
    /// 削除履歴に残す「誰が」
    pub operator: String,
    /// 紙に出す版(`VER4.5.0`)
    pub version: String,
    pub facts: Facts,
}

impl Facts {
    fn read(data: &J) -> Option<Facts> {
        let text = |k: &str| data.get(k)?.as_str().map(String::from);
        Some(Facts {
            version: text("version")?,
            display_name: text("display_name")?,
            problems: data.get("problems")?.as_array()?.iter().map(py_str).collect(),
            app_root: text("app_root")?,
            data_home: text("data_home")?,
            settings_file: text("settings_file")?,
            sqlite_file: text("sqlite_file")?,
            backup: text("backup")?,
            logs: text("logs")?,
            local_root: text("local_root")?,
            config_file: text("config_file")?,
            dist: text("dist")?.into(),
            dist_where: text("dist_where")?,
            dist_whole: text("dist_whole").filter(|t| !t.is_empty()).map(Into::into),
            admin: text("admin")?,
            admin_given: data.get("admin_given")?.as_bool()?,
        })
    }
}

impl Boot {
    pub fn read(data: &J) -> Option<Boot> {
        let text = |k: &str| data.get(k)?.as_str().map(String::from);
        let paths = |k: &str| data.get(k)?.as_array()?.iter().map(|h| h.as_str().map(PathBuf::from)).collect::<Option<_>>();
        Some(Boot {
            homes: paths("homes")?,
            backups: paths("backups")?,
            places: Places {
                app_dir: text("app_dir")?.into(),
                home: text("home")?.into(),
                data_dir: text("data_dir")?,
                master_dir: text("master_dir")?,
            },
            login: text("login")?,
            pc: text("pc")?,
            operator: text("operator")?,
            version: text("version")?,
            facts: Facts::read(data.get("facts")?)?,
        })
    }
}

pub struct Business {
    pub local: Arc<Local>,
    pub service: Arc<Service>,
    seen: Mutex<Seen>,
    /// 終わる前の送信を済ませたか(2回待たせない)
    left: AtomicBool,
}

impl Business {
    /// 印刷・表示だけ(試験)
    pub fn new(boot: Boot) -> Self {
        Self::with_host(boot, Arc::new(Silent), true)
    }

    /// `by_hand` なら、同期を自分では動かさない(試験)
    pub fn with_host(boot: Boot, host: Arc<dyn Host>, by_hand: bool) -> Self {
        let local = Arc::new(Local::new(boot, host));
        let service = local.logged("-", || Service::new(local.clone(), by_hand));
        Self { local, service, seen: Mutex::default(), left: AtomicBool::new(false) }
    }

    fn open(&self) -> Result<Connection, String> {
        self.local.connect().map_err(|e| error_text(&e))
    }

    /// 印刷用の1枚。読めなければ理由
    pub fn print(&self, year: i64, month: i64, now: NaiveDateTime) -> Result<String, String> {
        let (year, month) = print::clamp(year, month);
        let values = self.local.conf_checked()?;
        let my_line = sources::text(&values, "PCライン");
        let start = print::grid_start(year, month);
        let conn = connect_readonly(&self.local.file("calendar.db"), Duration::from_secs(5)).map_err(|e| format!("手元DB を開けません: {e}"))?;
        let records = records::month_records(&conn, start, start + Days::new(print::CELLS - 1))
            .map_err(|e| format!("手元DB を読めません: {}", error_text(&e)))?;
        drop(conn);
        let rights = self.local.rights(my_line);
        Ok(print::Sheet { year, month, records: &records, my_line, rights: &rights, now, version: &self.local.boot.version }.html())
    }

    /// 読むだけの口か
    pub fn reads(path: &str) -> bool {
        ["/api/calendar", "/api/workers", "/api/comment-targets", "/api/history", "/api/sync", "/api/settings", "/api/master"].contains(&path)
            || path.starts_with("/api/day/") || path.starts_with("/api/history/day/")
    }

    /// 終わる前に、未送信を送れるだけ送る。返すのは残した数
    fn leaving(&self, limit: Duration) -> i64 {
        self.left.store(true, Ordering::SeqCst);
        self.service.send_before_exit(limit)
    }

    /// 窓を閉じて終わるとき。もう送り終えていれば何もしない
    pub fn closing(&self, limit: Duration) {
        if !self.left.load(Ordering::SeqCst) {
            self.local.logged("-", || self.leaving(limit));
        }
        self.stop();
    }

    /// 画面が読むだけの口。受け持ちでない・指定を読めない・思わぬ失敗なら None(Python が答える)
    pub fn read(&self, path: &str, query: &[(String, String)], today: NaiveDate) -> Option<(u16, J)> {
        let given = |key: &str, default: i64| query.iter().find(|(k, _)| k == key).map_or(Some(default), |(_, v)| py_int(v));
        if path == "/api/sync" {
            return Some((200, self.service.to_json(today)));
        }
        if path == "/api/master" {
            let word = |key: &str, default: &str| query.iter().find(|(k, _)| k == key).map_or(default, |(_, v)| v.as_str()).to_string();
            let wish = master::Wish { query: word("q", ""), sort: word("sort", ""), desc: ["1", "true"].contains(&word("desc", "").as_str()) };
            return Some((200, master::page(&self.local, &word("table", store::MEMBERS), &wish)));
        }
        let conn = self.local.connect().ok()?;
        if path == "/api/settings" {
            return self.settings_view(&conn).ok().map(|v| (200, v));
        }
        let mine = self.local.my_line();
        if path == "/api/workers" {
            return screens::worker_options(&conn, &mine).ok().map(|v| (200, v));
        }
        let rights = self.local.rights(&mine);
        let eyes = Eyes { line: &mine, rights: &rights };
        use chrono::Datelike;
        let listed = || Choices::read(&conn, today, &eyes).ok()?;
        let not_listed = |text: String| Some(refuse(422, "not_listed", text));
        let done = match path {
            "/api/calendar" => {
                let (y, m) = (given("year", today.year().into())?, given("month", today.month().into())?);
                screens::month(&conn, y, m, today, &eyes).map(|mut v| {
                    v["sync"] = self.service.to_json(today);
                    v
                })
            }
            "/api/comment-targets" => screens::comment_targets(&conn, &eyes),
            "/api/history" => {
                let listed = listed()?;
                let Some(last) = listed.latest() else {
                    return Some((200, json!({"choices": listed.to_json(), "month": null})));
                };
                let (y, m) = (given("year", last.0)?, given("month", last.1)?);
                if !(1..=12).contains(&m) || !listed.has(y, m) {
                    return not_listed(format!("{y}年{m}月は履歴として選べません(選べるのは、登録がある最も古い月から先月までです)。"));
                }
                screens::history_month(&conn, y, m, today, &eyes, &listed).map(|v| json!({"choices": listed.to_json(), "month": v}))
            }
            _ => {
                if let Some(day) = path.strip_prefix("/api/day/") {
                    screens::day(&conn, screens::parse_date(day)?, &eyes)
                } else {
                    let day = screens::parse_date(path.strip_prefix("/api/history/day/")?)?;
                    if !listed()?.has(day.year().into(), day.month().into()) {
                        return not_listed("その日は履歴として選べません。".into());
                    }
                    screens::history_day(&conn, day, &eyes)
                }
            }
        };
        done.ok().map(|v| (200, v))
    }

    /// Python から頼まれた仕事。`Err` は思わぬ失敗(Python が記録番号を付けて断る)
    pub fn ask(&self, what: &str, given: &J, today: NaiveDate) -> Result<J, String> {
        let body = || given.get("body").and_then(J::as_object).cloned().unwrap_or_default();
        let reply = |work: fn(&Self, &Body, NaiveDate) -> Answer| work(self, &body(), today).map(|(status, body)| json!({"status": status, "body": body}));
        let limit = |k: &str| Duration::try_from_secs_f64(given.get(k).and_then(J::as_f64).unwrap_or(0.0)).unwrap_or_default();
        if let Some(done) = self.panel(what, &body(), today) {
            return done.map(|(status, body)| json!({"status": status, "body": body}));
        }
        match what {
            "rest" => reply(Self::rest),
            "comment" => reply(Self::comment),
            "delete" => reply(Self::delete),
            "sync" => {
                let s = self.service.status();
                Ok(json!({"state": s.state.key().to_uppercase(), "pending": s.pending, "message": s.message, "sent_at": s.sent_at, "received_at": s.received_at,
                          "busy": self.service.is_busy(), "configured": self.service.configured(), "reachable": self.service.reachable(), "enabled": self.service.enabled()}))
            }
            "busy" => Ok(self.service.is_busy().into()),
            "start" => {
                self.begin();
                Ok(J::Null)
            }
            "unsent" => Ok(self.service.unsent().into()),
            "before_exit" => Ok(self.leaving(limit("wait")).into()),
            other => Err(format!("知らない頼みです: {other}")),
        }
    }

    /// 終わる: 定期の同期を止める
    pub fn stop(&self) {
        self.service.stop();
    }
}
