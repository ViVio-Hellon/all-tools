//! 看板の業務(`alltools_biz::kanban`)と、看板の Python とのつなぎ目。
//!
//! 受け持つもの(台帳の 看2): 看板集計(画面・CSV の中身)・記録の検索・帳票。どれも読むだけ。
//! 画面の要求は Python が受け、鍵・画面の錠・操作の記録を済ませて、知らせ `ask` の「仕事」(`do`)として頼んでくる。
//! 大設定で Python の処理に戻してあれば頼んでこない。ここで答えられなければ、Python が自分で計算する

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;

use chrono::Local;
use serde_json::{json, Value};

use crate::bridge::Bridge;
use crate::inner::Line;

pub const ID: &str = "kanban";
/// Python に「exe が受け持てる」と伝える環境変数。値は、答えが exe から来たことを確かめる合言葉
pub const ENV: &str = "KANBAN_RUST";

/// 頼まれた仕事をして、答えを返す(知らせを読むスレッドは止めない)
pub fn begin(bridge: &Arc<Bridge>, secret: &str, ask: Value) {
    let line = Line::new(bridge, secret);
    thread::spawn(move || {
        let work = || alltools_biz::kanban::ask(ask["do"].as_str().unwrap_or(""), &ask["given"], Local::now().naive_local());
        let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err("処理が途中で止まりました".into()));
        let mut answer = match done {
            Ok(value) => json!({"value": value}),
            Err(why) => json!({"error": why}),
        };
        answer["call"] = ask["call"].clone();
        line.send("/api/inner/reply", &answer);
    });
}
