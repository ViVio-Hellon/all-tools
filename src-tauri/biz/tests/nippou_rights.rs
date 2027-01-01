//! 日8 アクセス権限・この端末のライン・直の時間の読み直し・テストモード: Python の答えと全件同じか
mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use alltools_biz::access_rights::Identity;
use alltools_biz::nippou::conf::Conf;
use alltools_biz::nippou::entry::screen::Recall;
use alltools_biz::nippou::line_view;
use alltools_biz::nippou::rights::{self, Rights};
use alltools_biz::nippou::shift_times::{describe, ShiftTimes};
use alltools_biz::nippou::store::{self, Store};
use alltools_biz::nippou::test_mode::TestMode;
use alltools_biz::nippou::work::{self, Work};
use alltools_biz::source_db::Copier;
use common::*;
use serde_json::{json, Value as J};

#[test]
fn 権限とラインと直の時間が全件同じ() {
    let (g, mut d) = (golden("日8_権限.json"), Diff::default());
    for (n, x) in list(&g["場面"]).iter().enumerate() {
        let root = Temp::new("biz_rights");
        let (hand, masters) = (root.0.join("手元"), root.0.join("家/NippouGwRef"));
        for dir in [hand.join("runtime"), masters.clone(), root.0.join("アプリ")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for file in list(&x["files"]) {
            let path = root.0.join(s(file));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        std::fs::write(hand.join("runtime/user_config.json"), x["端末"].to_string()).unwrap();
        let env: BTreeMap<String, String> = BTreeMap::new();
        let c = Conf::new(&root.0.join("アプリ"), &hand, &root.0.join("家"), Arc::new(move |k| env.get(k).cloned()));
        let me = Identity { login: s(&x["環境"]["USERNAME"]).into(), pc: s(&x["環境"]["COMPUTERNAME"]).into(), office: String::new() };
        store::ensure_schema(&rusqlite::Connection::open(hand.join("a.sqlite3")).unwrap()).unwrap();
        let store = Store::open(&hand.join("a.sqlite3")).unwrap();
        let (copier, rights, times, mut test) = (Copier::new(&hand.join("cache/source")), Rights::default(), ShiftTimes::default(), TestMode::default());
        let (mut w, mut now) = (Work::from_settings(&c), alltools_biz::pytime::iso_datetime("2026-08-03T06:50:00").unwrap());
        for (i, step) in list(&x["steps"]).iter().enumerate() {
            w.adopt_stored(&c);
            let act = s(&step["act"]);
            let text = |name: &str| step[name].as_str().unwrap_or("").to_string();
            if step["now"].is_string() {
                now = alltools_biz::pytime::iso_datetime(&text("now")).unwrap();
            }
            let mut notes: Vec<J> = Vec::new();
            let said = match act {
                "マスタ" => {
                    let path = masters.join(text("name"));
                    let _ = std::fs::remove_file(&path);
                    match &step["sql"] {
                        J::Null => std::fs::write(&path, "b".repeat(step["size"].as_u64().unwrap() as usize)).unwrap(),
                        sql => make_db(&path, sql),
                    }
                    J::Null
                }
                "消す" => {
                    let _ = std::fs::remove_file(masters.join(text("name")));
                    J::Null
                }
                "読む" => rights.load(&c, &copier, &me).json(),
                "当てる" => rights.apply(&c, &copier, &me, &mut w).json(),
                "ライン" => {
                    let _ = w.set_terminal_line(&c, &text("line"), &text("sub"));
                    J::Null
                }
                "呼出" => {
                    w.recall = Recall { active: true, date: "2026年8月1日".into(), line: text("line"), shift: "1直".into(), page: 2, was_current: false };
                    w.line = text("line");
                    J::Null
                }
                "戻る" => {
                    w.recall = Recall::default();
                    w.return_to_terminal();
                    J::Null
                }
                "覚え" => {
                    c.user.save_many([("terminal_line".to_string(), step["line"].clone()), ("terminal_maru_sub".to_string(), json!("3"))].into_iter().collect()).unwrap();
                    w.adopt_stored(&c);
                    J::Null
                }
                "時計" => json!(w.roll_over(&store.shift_rows().unwrap(), now)),
                "直の時間" => {
                    let at = chrono::Local::now().naive_local();
                    let got = if step["force"] == true { times.reload(&c, &copier, &store, at).unwrap() } else { times.refresh_if_changed(&c, &copier, &store, float(&json!({"f": step["at"].to_string()})), at).unwrap() };
                    got.map_or(J::Null, |t| json!(describe(&t)))
                }
                "テスト" => {
                    let note = if step["on"] == true { test.enter(&me.pc, &me.login, now) } else { test.leave("試し") };
                    notes.extend(note.map(|n| json!([n.message, n.action])));
                    test.json()
                }
                "管理者" => {
                    (w.admin, w.master_edit) = (step["admin"] == true, step["edit"] == true);
                    J::Null
                }
                other => panic!("{other}"),
            };
            let what = |k: &str| format!("場面{n} 手順{i} {act} {k} {}", x["端末"]);
            if step.get("said").is_some() {
                d.same(|| what("said"), &no_place(&step["said"], &root.0), &no_place(&said, &root.0));
            }
            d.same(|| what("記録"), &step["記録"], &json!(notes));
            let own = w.line.clone();
            let kept = |t: &str| (t.to_string(), line_view::resolve(t, &own, &rights), line_view::reads_local(t, &own, &c, &rights));
            let rows: Vec<J> = store.shift_rows().unwrap().iter().map(|r| json!([r.stored_key(), r.start, r.end, r.lines.join("、"), r.early, r.overtime])).collect();
            let seen = ["", " HVC ", "L-1"].map(kept);
            let got = json!({
                "ctx": [w.line, w.maru_sub, w.terminal_line, w.terminal_sub, w.from_settings, w.admin, w.master_edit, w.editor(&rights), w.line_known(&c)],
                "権限": [rights.current(&me).json(), rights.gate_reason(), rights.all_tabs(), rights.is_admin()], "知らせ": work::terminal_line_note(&c, &rights),
                "選べる": line_view::choices(&own, &c, &rights), "見る": seen, "直": rows, "端末": J::Object(c.user.load_all()),
            });
            d.same(|| what("後"), &step["後"], &no_place(&got, &root.0));
        }
    }
    d.end("日8 権限");
    assert_eq!(rights::UNREAD, "アクセス権限の表を読めませんでした");
}
