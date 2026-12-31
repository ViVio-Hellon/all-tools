//! カレンダーの業務(`alltools_biz::calendar`)と、画面・カレンダーの Python とのつなぎ目。
//!
//! 受け持つもの(台帳の 暦1〜暦3): 印刷用の1枚・月と日の表示・休みと連絡の登録と削除・履歴・共有との同期・
//! 設定・配布設定・マスタ管理。手元DB・設定ファイル・同期の持ち主はここ(ログファイルだけは Python が書く)。画面が読むだけの要求にはここで答え、書く要求は、Python が画面の鍵と
//! 送り元を確かめたあとで、知らせ `ask` の「仕事」(`do`)として頼んでくる。
//!
//! 受け持つのは、Python が「お願いします」(`ask`)と言ってきたときだけなので、大設定で Python の
//! 処理に戻してあれば、何もしない。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alltools_biz::calendar::local::Host;
use alltools_biz::calendar::{Boot, Business};
use alltools_biz::log::Level;
use alltools_biz::pyjson::jsonify_ascii;
use alltools_biz::pynum::py_int;
use axum::http::Request;
use chrono::{Datelike, Local};
use serde_json::{json, Value};

use crate::bridge::{Bridge, Reply};
use crate::inner::{has_token, query, Line};

pub const ID: &str = "calendar";
/// Python に「exe が受け持てる」と伝える環境変数。値は、記録が exe から来たことを確かめる合言葉
pub const ENV: &str = "CALENDAR_RUST";
/// 窓を閉じて終わるとき、未送信を送るのに使う上限
const EXIT_SEND: Duration = Duration::from_secs(5);
/// 起こし直しのとき、前の代の同期が終わるのを待つ上限
const LAST_SYNC: Duration = Duration::from_secs(20);

/// 業務から、記録と、ログの書き先のことを Python に頼む
struct Python(Line);

impl Host for Python {
    fn record(&self, name: &str, level: Level, trace: &str, text: &str) {
        let level = match level {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
        };
        self.0.send("/api/inner/record", &json!({"log": name, "level": level, "trace": trace, "text": text}));
    }

    fn logs(&self, again: bool) -> Result<Value, String> {
        let body = self.0.ask("/api/inner/logs", &json!({"again": again})).map_err(|e| format!("ログの書き先を聞けませんでした: {e}"))?;
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }
}

type Now = Option<(Arc<Business>, Line)>;

#[derive(Default)]
pub struct Front {
    now: Mutex<Now>,
    /// 何代目の Python か。始めているあいだに代わったら、始めない
    turn: AtomicU64,
}

impl Front {
    fn current(&self) -> Now {
        self.now.lock().unwrap().clone()
    }

    /// Python からの知らせ。はじめの1回は「お願いします」、そのあとは仕事の頼み
    pub fn begin(self: &Arc<Self>, bridge: &Arc<Bridge>, secret: &str, ask: Value) {
        if ask["release"] == true {
            return self.forget();
        }
        let line = Line::new(bridge, secret);
        if ask["do"].is_string() {
            let now = self.current();
            thread::spawn(move || work(now, &line, &ask));
            return;
        }
        let last = self.leave();
        let (me, turn) = (self.clone(), self.turn.load(Ordering::SeqCst));
        thread::spawn(move || {
            // 前の代の同期が動いていれば、終わってから始める(同じ手元DB を2つで使わない)
            let end = Instant::now() + LAST_SYNC;
            while last.as_ref().is_some_and(|(b, _)| b.service.is_busy()) && Instant::now() < end {
                thread::sleep(Duration::from_millis(50));
            }
            let Some(boot) = Boot::read(&ask) else {
                return line.follow(json!({"first": true, "problem": "exe とカレンダーの版が合いません。一式を入れ直してください"}));
            };
            let business = Arc::new(Business::with_host(boot, Arc::new(Python(line.clone())), false));
            {
                let mut now = me.now.lock().unwrap();
                if me.turn.load(Ordering::SeqCst) != turn {
                    return;
                }
                *now = Some((business, line.clone()));
            }
            line.follow(json!({"first": true, "problem": ""}));
        });
    }

    fn leave(&self) -> Now {
        let mut now = self.now.lock().unwrap();
        self.turn.fetch_add(1, Ordering::SeqCst);
        let gone = now.take();
        if let Some((business, line)) = &gone {
            line.alive.store(false, Ordering::SeqCst);
            business.stop();
        }
        gone
    }

    /// Python が終わった・起こし直した。次の「お願いします」まで受け持たない
    pub fn forget(&self) {
        self.leave();
    }

    /// 終わる前に、未送信を送れるだけ送る。Python の標準入力を閉じる**前に**呼ぶ(記録を書けるうちに)
    pub fn close(&self, limit: Duration) {
        if let Some((business, _)) = self.current() {
            business.closing(limit.min(EXIT_SEND));
        }
    }

    /// 画面の要求に答える。受け持ちでない・断る・読めないときは `None`(Python へ)。
    /// 断る文と記録番号は、これまでどおり Python の1か所で決める
    pub fn answer(&self, bridge: &Arc<Bridge>, request: &Request<Vec<u8>>) -> Option<Reply> {
        let path = request.uri().path();
        if request.method().as_str() != "GET" || !(path == "/print" || Business::reads(path)) {
            return None;
        }
        let (business, line) = self.current()?;
        let query = query(request);
        if !has_token(bridge, request, &query) {
            return None;
        }
        if path == "/print" {
            return print(&business, &line, &query);
        }
        let path = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
        let read = || business.local.logged("-", || business.read(&path, &query, Local::now().date_naive()));
        let (status, body) = catch_unwind(AssertUnwindSafe(read)).ok()??;
        (status == 200).then(|| reply("application/json", jsonify_ascii(&body)))
    }
}

/// Python から頼まれた仕事をして、答えを返す
fn work(now: Now, line: &Line, ask: &Value) {
    let trace = ask["trace"].as_str().unwrap_or("-");
    let (what, given) = (ask["do"].as_str().unwrap_or(""), &ask["given"]);
    let done = match now {
        None => Err("カレンダーの処理(exe)が始まっていません".to_string()),
        Some((business, _)) => {
            let work = || business.local.logged(trace, || business.ask(what, given, Local::now().date_naive()));
            catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("処理が途中で止まりました".into()))
        }
    };
    let mut answer = match done {
        Ok(value) => json!({"value": value}),
        Err(why) => json!({"error": why}),
    };
    answer["call"] = ask["call"].clone();
    line.send("/api/inner/reply", &answer);
}

fn print(business: &Business, line: &Line, query: &[(String, String)]) -> Option<Reply> {
    let now = Local::now().naive_local();
    let given = |key: &str, default: i64| query.iter().find(|(k, _)| k == key).map_or(Some(default), |(_, v)| py_int(v));
    let (year, month) = (given("year", now.year().into())?, given("month", now.month().into())?);
    let page = match business.print(year, month, now) {
        Ok(page) => page,
        Err(why) => {
            line.send("/api/inner/record", &json!({"log": "app.routes.calendar", "level": "WARNING",
                                                   "text": format!("exe で印刷用ページを作れないので、Python で作ります: {why}")}));
            return None;
        }
    };
    let (year, month) = alltools_biz::calendar::print::clamp(year, month);
    line.send("/api/inner/record", &json!({"log": "app.routes.calendar", "level": "INFO",
                                           "text": format!("印刷用ページを返しました: {year}年{month}月")}));
    // 文字の種類が2つ並ぶのは、いまの Python の応答のまま
    Some(reply("text/html; charset=utf-8; charset=utf-8", page))
}

fn reply(kind: &str, body: String) -> Reply {
    let headers = [("Content-Type", kind), ("Cache-Control", "no-store"), ("Referrer-Policy", "no-referrer"), ("X-Content-Type-Options", "nosniff")];
    Reply { status: 200, headers: headers.map(|(k, v)| (k.into(), v.into())).into(), body: body.into_bytes() }
}
