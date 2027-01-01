//! 日報の業務(`alltools_biz::nippou`)と、日報の Python とのつなぎ目。
//!
//! 受け持つもの(台帳の 日2): 月ごとの書き出し。画面の要求は Python が受け、知らせ `ask` の「仕事」(`do`)として頼んでくる。
//! 大設定で Python の処理に戻してあれば頼んでこない。**手元DB は開きっぱなしにしない**(仕事ごとに開いて閉じる)。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use alltools_biz::log;
use chrono::Local;
use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::inner::{Line, Logs};

pub const ID: &str = "nippou";
/// Python に「exe が受け持てる」と伝える環境変数。値は、答えが exe から来たことを確かめる合言葉
pub const ENV: &str = "NIPPOU_RUST";
/// 答えを返す前に、記録を渡し終えるのを待つ上限
const LOGS_LIMIT: Duration = Duration::from_secs(10);

/// Python からの頼み。知らせを読むスレッドは止めない
pub fn begin(bridge: &Arc<Bridge>, secret: &str, ask: Value) {
    let line = Line::new(bridge, secret);
    thread::spawn(move || {
        let logs = Logs::new(line.clone());
        let work = || log::with(logs.sink(""), || alltools_biz::nippou::ask(ask["do"].as_str().unwrap_or(""), &ask["given"], Local::now().naive_local()));
        let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("処理が途中で止まりました".into()));
        logs.flush(LOGS_LIMIT);
        let mut answer = match done {
            Ok(value) => json!({"value": value}),
            Err(why) => json!({"error": why}),
        };
        answer["call"] = ask["call"].clone();
        line.send("/api/inner/reply", &answer);
    });
}
