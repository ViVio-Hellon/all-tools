//! マスタ管理の道。元: `app/routes/master.py`

use std::sync::atomic::Ordering;

use serde_json::{json, Map, Value as J};

use super::doors::{say, Out, Req, Way};
use super::entry_doors::button;
use super::front::Nippou;
use super::master::{is_access_table, is_shift_table, status, Look, Master, No};
use super::progress::Step;
use super::shift::malformed;
use super::shift_times::describe;
use crate::log;
use crate::pyjson::py_str;

const ADMIN: &str = "nippou.master_admin";

pub(super) const WAYS: &[Way] = &[
    ("GET", "/api/master/browse", |me, req| {
        let arg = |n: &str| req.arg(n).to_string();
        let look = Look { file: arg("file"), table: arg("table"), query: arg("q"), sort: arg("sort"), sort_dir: arg("sort_dir") };
        Ok(say(200, &me.master(req).browse(&look, "")))
    }),
    ("POST", "/api/master/row/save", |me, req| me.master_write(req, |m, file, table, body| m.save_row(file, table, at(body, "key"), values(body), body.get("original").and_then(J::as_object)))),
    ("POST", "/api/master/row/add", |me, req| me.master_write(req, |m, file, table, body| m.add_row(file, table, values(body)))),
    ("POST", "/api/master/row/delete", |me, req| me.master_write(req, |m, file, table, body| m.delete_row(file, table, at(body, "key")))),
    ("POST", "/api/master/column/add", |me, req| {
        let body = req.body();
        button("master_add_column", "", &format!("{} / {} / {}", word(&body, "file"), word(&body, "table"), word(&body, "name")));
        me.master_write(req, |m, file, table, body| m.add_column(file, table, at(body, "name"), body.get("kind").unwrap_or(&J::Null), at(body, "initial")))
    }),
];

/// `str(body.get(名前, ""))`
pub(super) fn word(body: &Map<String, J>, name: &str) -> String {
    body.get(name).map_or_else(String::new, py_str)
}
static NONE: J = J::Null;
fn at<'a>(body: &'a Map<String, J>, name: &str) -> &'a J {
    body.get(name).unwrap_or(&NONE)
}
fn values(body: &Map<String, J>) -> &Map<String, J> {
    static EMPTY: std::sync::LazyLock<Map<String, J>> = std::sync::LazyLock::new(Map::new);
    body.get("values").and_then(J::as_object).unwrap_or(&EMPTY)
}

impl Nippou {
    pub(super) fn master(&self, req: &Req) -> Master<'_> {
        Master { conf: &self.conf, copier: &self.copier, now: req.now, who: (&self.me.pc, &self.me.login), unlocked: self.unlocked() }
    }

    fn master_write(&self, req: &Req, write: impl FnOnce(&Master, &str, &str, &Map<String, J>) -> Result<String, No>) -> Out {
        let body = req.body();
        let (file, table) = (word(&body, "file"), word(&body, "table"));
        let place = format!("{file} / {table}");
        let _watching = self.desk.jobs.watch("master");
        let step = |phase| self.desk.jobs.step(Step { phase, label: Some(&place), ..Step::default() });
        step("master_write");
        let done = write(&self.master(req), &file, &table, &body);
        step("reload");
        let mut more = json!({});
        let done = done.map(|told| {
            if file == "vc" {
                self.vc_edits.fetch_add(1, Ordering::SeqCst);
            }
            self.after_master(req, &file, &table, told, &mut more)
        });
        let look = Look { query: word(&body, "q"), sort: word(&body, "sort"), sort_dir: body.get("sort_dir").map_or_else(|| "asc".into(), py_str), file, table };
        let mut out = self.master(req).browse(&look, done.as_deref().unwrap_or(""));
        for (k, v) in more.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        Ok(match done {
            Ok(_) => say(200, &out),
            Err(No(reason, why)) => {
                out["error"] = json!({"code": reason, "message": why});
                say(status(reason), &out)
            }
        })
    }

    /// 直したことを、すぐ効かせる。知らせの文を返す
    fn after_master(&self, req: &Req, file: &str, table: &str, told: String, more: &mut J) -> String {
        if is_access_table(table) {
            let status = self.rights.load(&self.conf, &self.copier, &self.me);
            let all = status.all_tabs();
            more["all_tabs"] = all.into();
            let tabs = if all { " 左のタブ: 1〜8 全部。".into() } else { format!(" 左のタブ: 1・2・3・5・8 だけ(このPCの行に mode:fullaccess・Administrator がありません。このPC = {})。", self.me.describe()) };
            let wrong = if status.findings.is_empty() { String::new() } else { format!(" 表に読めない行が{}行あります(上の一覧)。", status.findings.len()) };
            return format!("{told} このPCの判定: {}。{tabs}{wrong}", status.summary());
        }
        if !is_shift_table(file, table) {
            return told;
        }
        let read = req.store().and_then(|store| Ok(self.times.reload(&self.conf, &self.copier, store, req.now)?.map(|times| (times, store.shift_rows()))));
        let (times, rows) = match read {
            Ok(Some((times, rows))) => (times, rows.unwrap_or_default()),
            other => {
                if let Err(e) = other {
                    log::error(ADMIN, &format!("直の時間を読み直せませんでした\n{e}"));
                }
                return format!("{told} ただし直の時間へはまだ効いていません。設定・管理者 →「マスタ」→「直の境界時刻」の「時間マスタを取り込む」を押してください。");
            }
        };
        let mut common: Vec<[&str; 3]> = Vec::new();
        for row in rows.iter().filter(|r| r.lines.is_empty()) {
            let new = [row.key.as_str(), &row.start, &row.end];
            match common.iter_mut().find(|c| c[0] == new[0]) {
                Some(old) => *old = new,
                None => common.push(new),
            }
        }
        more["shift_times"] = json!(common);
        let wrong = malformed(&times);
        let wrong = if wrong.is_empty() { String::new() } else { format!(" {} は時刻の形が違うので、控えの時刻で動いています。", wrong.join("・")) };
        format!("{told} 直の時間にもすぐ効かせました({})。{wrong}", describe(&times))
    }
}
