//! 日8 打てるタブは1つだけ・止まっていた時間を数えない時計: Python の答えと全件同じか
mod common;

use alltools_biz::awake_clock::Awake;
use alltools_biz::nippou::tabs::Tabs;
use common::*;
use serde_json::{json, Value as J};

#[test]
fn 打てるタブの決まりが全件同じ() {
    let (g, mut d) = (golden("日8_タブ.json"), Diff::default());
    for (n, steps) in list(&g["タブ"]).iter().enumerate() {
        let mut tabs = Tabs::default();
        for (i, x) in list(steps).iter().enumerate() {
            let (act, token, now, hidden) = (s(&x[0]), s(&x[1]), float(&x[2]), x[3] == true);
            let loaded = (!x[4].is_null()).then(|| float(&x[4]));
            let got = match act {
                "claim" => tabs.claim(token, now, hidden, loaded).json(),
                "ping" => tabs.ping(token, now, hidden).json(),
                "take" => tabs.take(token, now).json(),
                "hide" => {
                    tabs.hide(token, now);
                    J::Null
                }
                "release" => json!(tabs.release(token, now, loaded)),
                "write" => {
                    tabs.note_write(token, now);
                    J::Null
                }
                _ => json!([tabs.may_edit(token, now), tabs.stale(token)]),
            };
            d.same(|| format!("場面{n} 手順{i} {act} {token}"), &x[5], &enc_all(&got));
        }
    }
    d.end("日8 タブ");
}

#[test]
fn 止まっていた時間を数えない() {
    let (g, mut d) = (golden("日8_タブ.json"), Diff::default());
    for (n, steps) in list(&g["時計"]).iter().enumerate() {
        let clock = Awake::default();
        clock.start(100.0, 5000.0);
        for (i, x) in list(steps).iter().enumerate() {
            let got = clock.observe(float(&x[0]), float(&x[1]));
            d.same(|| format!("場面{n} 手順{i}"), &json!([x[2], x[3]]), &enc_all(&json!([got, clock.last_resume()])));
        }
    }
    d.end("日8 時計");
}
