//! カレンダー(`tools/calendar`)の業務の Rust 版。台帳の 暦1(印刷)・暦2(休み・連絡・履歴・同期)・暦3(設定・マスタ)。
//!
//! 手元DB・設定ファイル・ログファイルと、共有への書き込みの持ち主はここ。画面の道は [`desk`]

pub mod access;
pub mod admin;
pub mod browse;
pub mod deletes;
pub mod desk;
pub mod diary;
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
pub mod report;
pub mod rules;
pub mod screen;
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
use serde_json::json;

use entry::{refuse, Answer, Body, Seen};
use local::{Host, Local, Silent};
use screens::{Choices, Eyes};
use sources::Places;
use sync::Service;

use crate::connection::connect_readonly;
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

/// 始めるときに決まるもの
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
        let values = self.local.conf();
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
            || ["/api/day/", "/api/history/day/"].iter().any(|head| path.strip_prefix(head).is_some_and(|day| !day.is_empty()))
    }

    /// 終わる前に、未送信を送れるだけ送る。返すのは残した数
    pub fn leaving(&self, limit: Duration) -> i64 {
        self.left.store(true, Ordering::SeqCst);
        self.service.send_before_exit(limit)
    }

    /// 画面が読むだけの口。受け持ちでなければ `None`
    pub fn read(&self, path: &str, query: &[(String, String)], today: NaiveDate) -> Option<Answer> {
        Self::reads(path).then(|| self.view(path, query, today))
    }

    fn view(&self, path: &str, query: &[(String, String)], today: NaiveDate) -> Answer {
        const DAY: &str = "日付の形式が正しくありません。";
        const MONTH: &str = "年月の指定が正しくありません。";
        let given = |key: &str, default: i64| query.iter().find(|(k, _)| k == key).map_or(Some(default), |(_, v)| py_int(v));
        let bad = |message: &str| Ok(refuse(400, "bad_request", message));
        let sql = |e: rusqlite::Error| error_text(&e);
        if path == "/api/sync" {
            return Ok((200, self.service.to_json(today)));
        }
        if path == "/api/master" {
            let word = |key: &str, default: &str| query.iter().find(|(k, _)| k == key).map_or(default, |(_, v)| v.as_str()).to_string();
            let wish = master::Wish { query: word("q", ""), sort: word("sort", ""), desc: ["1", "true"].contains(&word("desc", "").as_str()) };
            return Ok((200, master::page(&self.local, &word("table", store::MEMBERS), &wish)));
        }
        // 日付は、手元DB を開く前に確かめる
        let day = match path.strip_prefix("/api/day/").or_else(|| path.strip_prefix("/api/history/day/")) {
            Some(text) => match screens::parse_date(text) {
                Some(day) => Some(day),
                None => return bad(DAY),
            },
            None => None,
        };
        let conn = self.open()?;
        if path == "/api/settings" {
            return Ok((200, self.settings_view(&conn)?));
        }
        let mine = self.local.my_line();
        if path == "/api/workers" {
            return Ok((200, screens::worker_options(&conn, &mine).map_err(sql)?));
        }
        let rights = self.local.rights(&mine);
        let eyes = Eyes { line: &mine, rights: &rights };
        use chrono::Datelike;
        let listed = || Choices::read(&conn, today, &eyes).map_err(sql)?.ok_or_else(|| "年月の形を読めない登録があります".to_string());
        let not_listed = |text: String| Ok(refuse(422, "not_listed", text));
        let done = match (path, day) {
            ("/api/calendar", _) => {
                let (Some(y), Some(m)) = (given("year", today.year().into()), given("month", today.month().into())) else { return bad(MONTH) };
                screens::month(&conn, y, m, today, &eyes).map(|mut v| {
                    v["sync"] = self.service.to_json(today);
                    v
                })
            }
            ("/api/comment-targets", _) => screens::comment_targets(&conn, &eyes),
            (path, Some(day)) if path.starts_with("/api/day/") => screens::day(&conn, day, &eyes),
            (_, Some(day)) => {
                if !listed()?.has(day.year().into(), day.month().into()) {
                    return not_listed("その日は履歴として選べません。".into());
                }
                screens::history_day(&conn, day, &eyes)
            }
            _ => {
                let listed = listed()?;
                let Some(last) = listed.latest() else {
                    return Ok((200, json!({"choices": listed.to_json(), "month": null})));
                };
                let (Some(y), Some(m)) = (given("year", last.0), given("month", last.1)) else { return bad(MONTH) };
                if !(1..=12).contains(&m) || !listed.has(y, m) {
                    return not_listed(format!("{y}年{m}月は履歴として選べません(選べるのは、登録がある最も古い月から先月までです)。"));
                }
                screens::history_month(&conn, y, m, today, &eyes, &listed).map(|v| json!({"choices": listed.to_json(), "month": v}))
            }
        };
        Ok((200, done.map_err(sql)?))
    }

    /// 画面が書くだけの口か(`/api/` の後ろの道)
    pub fn writes(what: &str) -> bool {
        ["rest", "comment", "delete"].contains(&what) || panel::work(what)
    }

    /// 画面が書く口(`/api/` の後ろの道)。受け持ちでなければ `None`
    pub fn post(&self, what: &str, body: &Body, today: NaiveDate) -> Option<Answer> {
        Some(match what {
            "rest" => self.rest(body, today),
            "comment" => self.comment(body, today),
            "delete" => self.delete(body, today),
            what => return self.panel(what, body, today),
        })
    }

    /// 終わる: 定期の同期を止める
    pub fn stop(&self) {
        self.service.stop();
    }
}
