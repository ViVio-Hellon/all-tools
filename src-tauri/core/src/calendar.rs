//! カレンダーの業務(`alltools_biz::calendar`)と、画面・カレンダーの Python とのつなぎ目。
//!
//! いま受け持つのは印刷用の1枚(`/print`)だけ(台帳の 暦1)。手元DB・設定・カレンダーマスタは
//! 読むだけで、書くのは Python だけ。受け持つのは、Python が「お願いします」(知らせ `ask`)と
//! 言ってきたときだけなので、大設定で Python の処理に戻してあれば、何もしない。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use alltools_biz::calendar::{Boot, Business};
use alltools_biz::pynum::py_int;
use axum::http::Request;
use chrono::{Datelike, Local};
use serde_json::{json, Value};

use crate::bridge::{Bridge, Reply};
use crate::inner::{has_token, query, Line};

pub const ID: &str = "calendar";
/// Python に「exe が受け持てる」と伝える環境変数。値は、記録が exe から来たことを確かめる合言葉
pub const ENV: &str = "CALENDAR_RUST";

#[derive(Default)]
pub struct Front {
    now: Mutex<Option<(Arc<Business>, Line)>>,
}

impl Front {
    /// Python からの「お願いします」。形が違えば受け持たない(Python が答え続ける)
    pub fn begin(&self, bridge: &Arc<Bridge>, secret: &str, ask: &Value) {
        self.forget();
        match Boot::read(ask) {
            Some(boot) => *self.now.lock().unwrap() = Some((Arc::new(Business::new(boot)), Line::new(bridge, secret))),
            None => bridge.shell_log("カレンダー: 渡された置き場所を読めないので、印刷も Python が答えます"),
        }
    }

    /// Python が終わった・起こし直した。次の「お願いします」まで受け持たない
    pub fn forget(&self) {
        if let Some((_, line)) = self.now.lock().unwrap().take() {
            line.alive.store(false, Ordering::SeqCst);
        }
    }

    /// 画面の要求に答える。受け持ちでない・断る・読めないときは `None`(Python へ)。
    /// 断る文と記録番号は、これまでどおり Python の1か所で決める
    pub fn answer(&self, bridge: &Arc<Bridge>, request: &Request<Vec<u8>>) -> Option<Reply> {
        if (request.method().as_str(), request.uri().path()) != ("GET", "/print") {
            return None;
        }
        let (business, line) = self.now.lock().unwrap().clone()?;
        let query = query(request);
        if !has_token(bridge, request, &query) {
            return None;
        }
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
        let headers = [
            // 文字の種類が2つ並ぶのは、いまの Python の応答のまま
            ("Content-Type", "text/html; charset=utf-8; charset=utf-8"),
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "no-referrer"),
            ("X-Content-Type-Options", "nosniff"),
        ];
        Some(Reply { status: 200, headers: headers.map(|(k, v)| (k.into(), v.into())).into(), body: page.into_bytes() })
    }
}
