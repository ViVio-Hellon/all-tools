//! ページを消す(元: `services/shift_removal.py` `app/routes/removal.py`)
//!
//! - 消す前に、消すページだけの控えを `消した日報` に残す。残せなければ何も消さない
//! - 手元から消したあと、共有からも消すかを聞く。届かなければ「共有はまだ」として残す

use std::collections::BTreeSet;
use std::path::PathBuf;

use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value as J};

use super::doors::{refuse, say, Out, Req, Way};
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::hand::{key_params, THE_PAGE};
use super::lots::day_of;
use super::master_doors::word as told_as;
use super::send::{new_id, refused};
use super::store::{ensure_schema, page_text, raw, shift_key, why, Done, Key, PageKey, Store};
use super::test_mode::who_text;
use super::{backup, text};
use crate::access_bridge::is_sqlite;
use crate::line_names::{label, DEFINITIONS};
use crate::log;
use crate::pyjson::{py_str, text_or_empty, truthy};
use crate::pynum::{py_int, strip, Value};
use crate::pyos;
use crate::pystr::head;
use crate::sqlite_toolkit::{error_text, Row};

const NAME: &str = "nippou.services.shift_removal";
const KINDS: [(&str, &str); 3] = [("all", "手元のページ(指定して選ぶ)"), ("test", "テストデータ"), ("empty", "中身の無いページ")];
const LIST_LIMIT: usize = 300;
const KEPT: &str = "消した日報";
const PENDING: &str = "pending";
/// まだ答えていない・届かなかった
const OPEN: &str = "shared IN ('', 'pending')";
/// 中身として数えない列
const KEY_COLUMNS: [&str; 5] = ["report_date", "line", "shift", "page", "row_no"];

pub(super) const WAYS: &[Way] = &[("GET", "/api/settings/removal", Nippou::removal_list), ("POST", "/api/settings/removal/delete", Nippou::removal_delete), ("POST", "/api/settings/removal/shared", Nippou::removal_shared)];

pub(super) fn page_label(key: &PageKey) -> String {
    format!("{} {} {} 第{}ページ", key.0, label(&key.1, ""), key.2, key.3)
}
fn state_label(shared: &str) -> &'static str {
    if shared == PENDING { "共有はまだ(届かなかった)" } else { "共有はまだ(答えていません)" }
}

/// 表の行を、列の名前で引けるように読む
fn rows(conn: &Connection, sql: &str, given: &[Value]) -> Done<Vec<Row>> {
    let read = || -> rusqlite::Result<Vec<Row>> {
        let mut st = conn.prepare(sql)?;
        let names: Vec<String> = st.column_names().iter().map(|n| n.to_string()).collect();
        let found = st.query_map(params_from_iter(given), |r| names.iter().enumerate().map(|(i, n)| Ok((n.clone(), raw(r.get_ref(i)?)))).collect::<rusqlite::Result<Vec<_>>>().map(Row))?.collect();
        found
    };
    read().map_err(why)
}
fn say_cell(r: &Row, name: &str) -> String {
    r.get(name).text_or_empty()
}
fn number(r: &Row, name: &str) -> i64 {
    if let Value::Int(n) = r.get(name) { *n } else { 0 }
}
fn key_of(r: &Row) -> PageKey {
    (say_cell(r, "report_date"), say_cell(r, "line"), say_cell(r, "shift"), number(r, "page"))
}
/// 一覧を出したときの中身の印
fn stamp(r: &Row) -> String {
    format!("{}|{}", say_cell(r, "saved_at"), say_cell(r, "content_hash"))
}
fn was_sent(r: &Row) -> bool {
    r.get("synced_at").truthy() || r.get("synced_hash").truthy()
}

/// (打ってある行の数, 中身が無いか)。1行目に前のページから写した時刻だけなら、中身は無い
pub(super) fn contents(conn: &Connection, key: &PageKey) -> Done<(usize, bool)> {
    let (mut filled, mut empty) = (0, true);
    for r in rows(conn, &format!("SELECT * FROM daily_detail WHERE {THE_PAGE}"), &key_params(key))? {
        let names: Vec<&str> = r.0.iter().filter(|(n, v)| !KEY_COLUMNS.contains(&n.as_str()) && !strip(&v.text_or_empty()).is_empty()).map(|(n, _)| n.as_str()).collect();
        filled += usize::from(!names.is_empty());
        empty &= names.is_empty() || number(&r, "row_no") == 1 && names.iter().all(|n| ["kz", "kh"].contains(n));
    }
    Ok((filled, empty))
}

fn open_removals(store: &Store) -> Done<J> {
    Ok(rows(store.conn(), &format!("SELECT * FROM page_removal WHERE {OPEN} ORDER BY removed_at DESC, report_date, shift, page LIMIT 200"), &[])?.iter().map(|r| {
        let shared = say_cell(r, "shared");
        json!({"id": say_cell(r, "id"), "key_text": page_label(&key_of(r)), "removed_at": head(&say_cell(r, "removed_at"), 16).replace('T', " "), "shared": shared, "state": state_label(&shared), "detail": say_cell(r, "shared_detail"), "test": number(r, "test_mark") != 0})
    }).collect())
}
/// 答えを待っている記録のうち、選ばれたもの
fn chosen(store: &Store, ids: &[String]) -> Done<Vec<Row>> {
    let marks = vec!["?"; ids.len()].join(", ");
    rows(store.conn(), &format!("SELECT * FROM page_removal WHERE {OPEN} AND id IN ({marks}) ORDER BY removed_at DESC, report_date, shift, page LIMIT 500"), &ids.iter().map(|i| i.as_str().into()).collect::<Vec<_>>())
}

/// 送られてきた1ページ: 鍵・印・選んだわけ
fn item(v: &J) -> Option<(PageKey, String, &'static str)> {
    let v = v.as_object()?;
    let page = match v.get("page") {
        None | Some(J::Null) => return None,
        Some(J::Bool(b)) => i64::from(*b),
        Some(J::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|x| x as i64))?,
        Some(J::String(t)) => py_int(strip(t))?,
        Some(_) => return None,
    };
    let word = |n: &str| strip(&told_as(v, n)).to_string();
    let key = (word("report_date"), word("line"), word("shift"), page);
    if key.0.is_empty() || key.1.is_empty() || key.2.is_empty() || page <= 0 {
        return None;
    }
    let reason = v.get("reason").map_or_else(String::new, text_or_empty);
    Some((key, v.get("stamp").map_or_else(String::new, text_or_empty), KINDS.iter().find(|k| k.0 == reason).unwrap_or(&KINDS[0]).0))
}

/// 消してよいと分かったページ
struct Gone {
    key: PageKey,
    reason: &'static str,
    head: Row,
    rows: usize,
}

/// 5つまで並べて、残りは数だけ
fn first_few(all: &[String], most: usize) -> String {
    let more = if all.len() > most { format!(" ほか{}ページ", all.len() - most) } else { String::new() };
    format!("{}{more}", all.iter().take(most).cloned().collect::<Vec<_>>().join(" / "))
}

impl Nippou {
    fn not_admin(&self) -> Option<crate::http::Answer> {
        (!held(&self.work).admin).then(|| refuse(403, "not_admin", "ページを消すのは管理者モードでのみ可能です"))
    }

    fn removal_list(&self, req: &Req) -> Out {
        let (asked, store) = (req.arg("kind"), req.store()?);
        let (kind, title) = *KINDS.iter().find(|k| k.0 == asked).unwrap_or(&KINDS[0]);
        let (day, line, shift) = (strip(req.arg("day")), strip(req.arg("line")), strip(req.arg("shift")));
        let (mut wheres, mut given): (Vec<&str>, Vec<Value>) = (vec![], vec![]);
        for (name, value) in [("line=?", line), ("shift=?", shift)].into_iter().filter(|w| !w.1.is_empty()) {
            wheres.push(name);
            given.push(value.into());
        }
        if kind == "test" {
            wheres.push("test_mark<>0");
        }
        let filter = if wheres.is_empty() { String::new() } else { format!(" WHERE {}", wheres.join(" AND ")) };
        let conn = store.conn();
        let day_text = |r: &Row| day_of(&say_cell(r, "report_date")).map_or_else(String::new, |d| d.to_string());
        let mut heads = rows(conn, &format!("SELECT report_date, line, shift, page, worker, saved_at, dirty, synced_at, synced_hash, content_hash, test_mark FROM daily_header{filter}"), &given)?;
        heads.retain(|r| day.is_empty() || day_text(r) == day);
        let order = |r: &Row| (day_of(&say_cell(r, "report_date")), say_cell(r, "shift"), number(r, "page"));
        heads.sort_by_cached_key(|r| std::cmp::Reverse(order(r)));
        let (mut pages, mut cut) = (Vec::new(), false);
        for h in &heads {
            if kind == "all" && pages.len() >= LIST_LIMIT {
                cut = true;
                break;
            }
            let key = key_of(h);
            let (filled, empty) = contents(conn, &key)?;
            if kind == "empty" && !empty {
                continue;
            }
            pages.push(json!({"report_date": key.0, "line": key.1, "line_label": label(&key.1, ""), "shift": key.2, "page": key.3, "worker": say_cell(h, "worker"), "saved_at": head(&say_cell(h, "saved_at"), 16).replace('T', " "), "rows": filled,
                "test": number(h, "test_mark") != 0, "empty": empty, "sent": was_sent(h), "unsent": h.get("dirty").truthy(), "stamp": stamp(h), "key_text": page_label(&key), "day": day_text(h)}));
        }
        let count = |filter: &str| -> Done<i64> { Ok(rows(conn, &format!("SELECT COUNT(*) AS n FROM daily_header{filter}"), &[])?.first().map_or(0, |r| number(r, "n"))) };
        let names = |column: &str| -> Done<Vec<String>> { Ok(rows(conn, &format!("SELECT DISTINCT {column} AS n FROM daily_header"), &[])?.iter().map(|r| say_cell(r, "n")).filter(|n| !n.is_empty()).collect()) };
        let (mut lines, mut shifts) = (names("line")?, names("shift")?);
        lines.sort_by_key(|l| (DEFINITIONS.iter().position(|d| d.official == l).unwrap_or(DEFINITIONS.len()), l.clone()));
        shifts.sort_by(|a, b| shift_key(a).cmp(&shift_key(b)));
        let told = if pages.is_empty() { format!("{title}は見つかりませんでした") } else { format!("{title}: {}ページ{}", pages.len(), if cut { "(多いので新しい日から先だけ)" } else { "" }) };
        Ok(say(200, &json!({"kind": kind, "pages": pages, "truncated": cut, "limit": LIST_LIMIT, "counts": {"test": count(" WHERE test_mark<>0")?, "all": count("")?}, "headline": told, "open": open_removals(store)?,
            "choices": {"lines": lines.iter().map(|l| json!({"code": l, "label": label(l, "")})).collect::<Vec<_>>(), "shifts": shifts.iter().map(|s| json!({"code": s, "label": s})).collect::<Vec<_>>()}, "admin": held(&self.work).admin})))
    }

    /// 消す前の控え。消すページだけを、別のファイルに写す
    fn keep_before(&self, store: &Store, gone: &[Gone], now: chrono::NaiveDateTime) -> Result<PathBuf, String> {
        let folder = self.conf.local.join(KEPT);
        pyos::make_dirs(&folder)?;
        let pc: String = (if self.me.pc.is_empty() { "PC" } else { &self.me.pc }).chars().map(|c| if c.is_alphanumeric() || "-_".contains(c) { c } else { '_' }).collect();
        let base = format!("消す前_{}_{pc}", now.format("%Y%m%d-%H%M%S"));
        let path = (1..).map(|n| folder.join(if n == 1 { format!("{base}.sqlite3") } else { format!("{base}_{n}.sqlite3") })).find(|p| !p.exists()).unwrap_or_default();
        let copy = || -> rusqlite::Result<usize> {
            let mut conn = Connection::open(&path)?;
            ensure_schema(&conn)?;
            let all = conn.transaction()?;
            for g in gone {
                backup::copy_page(store.conn(), &all, &g.key)?;
            }
            all.commit()?;
            conn.query_row("SELECT COUNT(*) FROM daily_header", [], |r| r.get(0))
        };
        match copy().map_err(|e| error_text(&e))? {
            n if n == gone.len() => Ok(path),
            n => Err(format!("控えに写せたのは {n}/{}ページでした: {}", gone.len(), path.display())),
        }
    }

    fn tell_removed(&self, req: &Req, message: &str, pages: &[String], mut more: J) {
        let who = who_text(&self.me.pc, &self.me.login);
        (more["where"], more["key"]) = (who.as_str().into(), pages.join(" / ").into());
        self.diary.note(&format!("{message}({who})"), more, req.asked());
    }

    fn removal_delete(&self, req: &Req) -> Out {
        if let Some(no) = self.not_admin() {
            return Ok(no);
        }
        let body = req.body();
        let Some(items) = body.get("items").and_then(J::as_array).filter(|i| !i.is_empty()) else { return Ok(refuse(400, "bad_input", "消すページを選んでください")) };
        button("pages_remove", "", &format!("{}ページ", items.len()));
        let store = req.store()?;
        let (mut seen, mut ok, mut skipped) = (BTreeSet::new(), Vec::new(), Vec::new());
        for (key, mark, reason) in items.iter().filter_map(item) {
            if !seen.insert(key.clone()) {
                continue;
            }
            let found = rows(store.conn(), &format!("SELECT * FROM daily_header WHERE {THE_PAGE}"), &key_params(&key))?.into_iter().next();
            match found {
                None => skipped.push((page_label(&key), "もう消えています")),
                Some(head) if mark != stamp(&head) => skipped.push((page_label(&key), "一覧を出したあとに保存されたので消していません(探し直してから選んでください)")),
                Some(head) => ok.push(Gone { rows: contents(store.conn(), &key)?.0, key, reason, head }),
            }
        }
        let (mut removed, mut ids, mut kept) = (Vec::new(), Vec::<String>::new(), String::new());
        if !ok.is_empty() {
            kept = match self.keep_before(store, &ok, req.now) {
                Ok(path) => path.display().to_string(),
                Err(e) => {
                    log::error(NAME, &format!("消す前の控えを残せませんでした(消していません)\n{e}"));
                    return Ok(refuse(500, "not_kept", &format!("消す前の控えを残せなかったので、何も消していません: {e}")));
                }
            };
        }
        let (pc, login, mut shifts) = (&self.me.pc, &self.me.login, BTreeSet::<Key>::new());
        for Gone { key, reason, head, rows } in ok {
            if !self.desk.delete_page(&key)? {
                skipped.push((page_label(&key), "もう消えています"));
                continue;
            }
            let (id, test, was_sent) = (new_id(), number(&head, "test_mark"), was_sent(&head));
            self.desk.hand("removal", json!({"rows": [{"id": id, "report_date": key.0, "line": key.1, "shift": key.2, "page": key.3, "removed_at": req.now.format("%Y-%m-%dT%H:%M:%S").to_string(), "terminal": pc, "login": login, "reason": reason, "rows": rows,
                "content_hash": say_cell(&head, "content_hash"), "test_mark": test, "was_sent": i64::from(was_sent), "kept_file": kept, "shared": "", "shared_at": "", "shared_detail": ""}]}))?;
            removed.push(json!({"id": id, "key_text": page_label(&key), "rows": rows, "test": test != 0, "sent": was_sent}));
            ids.push(id);
            log::warn(NAME, &format!("手元からページを消しました key={} rows={rows} test={} pc={pc} login={login} 控え={kept}", page_text(&key), if test != 0 { "True" } else { "False" }));
            shifts.insert((key.0, key.1, key.2));
        }
        for note in self.desk.settle(&shifts.into_iter().collect::<Vec<_>>(), false)? {
            log::info(NAME, &format!("直を消したあと: {note}"));
        }
        let labels: Vec<String> = removed.iter().map(|r| text(r, "key_text").to_string()).collect();
        let mut told = Vec::new();
        if !removed.is_empty() {
            self.tell_removed(req, &format!("手元から {}ページを消しました: {}", removed.len(), first_few(&labels, 10)), &labels, json!({"action": "pages_removed", "input": format!("控え: {kept}")}));
            told.push(format!("手元から {}ページを消しました(控え: {kept})", removed.len()));
        }
        if !skipped.is_empty() {
            let why: Vec<String> = skipped.iter().map(|(k, w)| format!("{k} … {w}")).collect();
            told.push(format!("{}ページは消していません: {}", skipped.len(), first_few(&why, 5)));
        }
        let message = if told.is_empty() { "消すページがありませんでした".into() } else { told.join("。") };
        let skipped: Vec<J> = skipped.iter().map(|(k, w)| json!({"key_text": k, "why": w})).collect();
        Ok(say(if removed.is_empty() { 422 } else { 200 }, &json!({"removed": removed, "skipped": skipped, "ask_shared": !ids.is_empty(), "ids": ids, "kept_file": kept, "error": "", "message": message})))
    }

    fn set_shared(&self, ids: &[String], state: &str, detail: &str) -> Done<()> {
        self.desk.hand("removal_state", json!({"ids": ids, "state": state, "detail": detail})).map(|_| ())
    }

    fn removal_shared(&self, req: &Req) -> Out {
        if let Some(no) = self.not_admin() {
            return Ok(no);
        }
        let body = req.body();
        let ids: Vec<String> = body.get("ids").and_then(J::as_array).into_iter().flatten().map(py_str).filter(|i| !strip(i).is_empty()).collect();
        if ids.is_empty() {
            return Ok(refuse(400, "bad_input", "どの記録かが分かりません"));
        }
        let (store, extra) = (req.store()?, format!("{}件", ids.len()));
        if !body.get("remove").is_some_and(truthy) {
            button("pages_remove_local_only", "", &extra);
            let found = chosen(store, &ids)?;
            self.set_shared(&found.iter().map(|r| say_cell(r, "id")).collect::<Vec<_>>(), "local", "共有からは消さない(いいえ)")?;
            let n = found.len();
            if n > 0 {
                self.tell_removed(req, &format!("消したページを共有からは消さないことにしました({n}ページ)"), &found.iter().map(|r| page_label(&key_of(r))).collect::<Vec<_>>(), json!({"action": "pages_removed_local_only"}));
            }
            return Ok(say(200, &json!({"local": n, "message": format!("共有からは消しませんでした(手元だけ消しました: {n}ページ)"), "open": open_removals(store)?})));
        }
        button("pages_remove_shared", "", &extra);
        let mut out = self.remove_shared(req, store, &ids)?;
        out["open"] = open_removals(store)?;
        Ok(say(if out["pending"].as_array().is_some_and(|p| !p.is_empty()) { 503 } else { 200 }, &out))
    }

    fn remove_shared(&self, req: &Req, store: &Store, ids: &[String]) -> Done<J> {
        let (mut skipped, mut targets) = (Vec::new(), Vec::<(String, PageKey)>::new());
        for r in chosen(store, ids)? {
            let (id, key) = (say_cell(&r, "id"), key_of(&r));
            if store.page_numbers(&(key.0.clone(), key.1.clone(), key.2.clone()))?.contains(&key.3) {
                self.set_shared(&[id], "skipped", "手元にまた保存されたので、共有からは消していません")?;
                skipped.push(page_label(&key));
            } else {
                targets.push((id, key));
            }
        }
        let (mut done, mut pending, mut error, mut count) = (Vec::new(), Vec::new(), String::new(), 0);
        if !targets.is_empty() {
            let (ids, keys): (Vec<String>, Vec<PageKey>) = targets.into_iter().unzip();
            let labels: Vec<String> = keys.iter().map(page_label).collect();
            let mut shifts = Vec::new();
            for shift in keys.iter().map(|k| (k.0.clone(), k.1.clone(), k.2.clone())).collect::<BTreeSet<Key>>() {
                if store.page_numbers(&shift)?.is_empty() {
                    shifts.push(shift);
                }
            }
            let shown = format!("[{}]", keys.iter().map(page_text).collect::<Vec<_>>().join(", "));
            match self.take_from_shared(&keys, &shifts) {
                Ok((rows, detail)) => {
                    self.set_shared(&ids, "done", &detail)?;
                    log::warn(NAME, &format!("共有からもページを消しました keys={shown} pc={} login={} {detail}", self.me.pc, self.me.login));
                    self.tell_removed(req, &format!("共有の日報データからも {}ページを消しました: {}", keys.len(), labels.iter().take(10).cloned().collect::<Vec<_>>().join(" / ")), &labels, json!({"action": "pages_removed_shared", "cause": detail}));
                    (done, count) = (labels, rows);
                    self.desk.standard_gone(&shifts);
                }
                Err(e) => {
                    self.set_shared(&ids, PENDING, &e)?;
                    log::warn(NAME, &format!("共有から消せませんでした(手元は消したまま。共有はまだ) keys={shown}: {e}"));
                    self.tell_removed(req, &format!("消したページを共有の日報データから消せませんでした({}ページ): {e}", keys.len()), &labels, json!({"kind": "warn", "action": "pages_removed_shared_failed"}));
                    (pending, error) = (labels, e);
                }
            }
        }
        let mut told = Vec::new();
        if !done.is_empty() {
            told.push(format!("共有の日報データからも {}ページを消しました", done.len()));
        }
        if !pending.is_empty() {
            told.push(format!("共有の日報データからは消せませんでした({error})。{}ページは「共有はまだ」として残しています ── 共有に届くようになったら、この面の「共有からまだ消していないページ」から消せます", pending.len()));
        }
        if !skipped.is_empty() {
            told.push(format!("{}ページは共有から消していません(手元にまた保存されています):{}", skipped.len(), skipped.iter().take(5).cloned().collect::<Vec<_>>().join(" / ")));
        }
        let message = if told.is_empty() { "共有から消すページはありませんでした".into() } else { told.join("。") };
        Ok(json!({"done": done, "skipped": skipped, "pending": pending, "error": error, "rows": count, "message": message}))
    }

    /// 共有の日報データから消す。(消した行の数, 記録に残す文)か、消せなかったわけ
    fn take_from_shared(&self, keys: &[PageKey], shifts: &[Key]) -> Result<(i64, String), String> {
        let got = self.desk.share("remove", json!({"keys": keys, "shifts": shifts}))?;
        if got["ok"] == true {
            if !is_sqlite(&self.conf.access_db()) {
                return Ok((0, "共有(Access)から消しました".into()));
            }
            let [head, detail, summary] = ["header_rows", "detail_rows", "summary_rows"].map(|k| got[k].as_i64().unwrap_or(0));
            return Ok((head + detail + summary, format!("見出し{head}行・明細{detail}行・集計{summary}行を消しました")));
        }
        Err(match (text(&got, "unread"), got.get("kind").is_some()) {
            ("", true) => {
                let (full, plain) = refused(&got);
                format!("共有(Access)から消せませんでした: {}", if got["number"].is_null() { full } else { plain })
            }
            ("", false) => text(&got, "error").into(),
            (why, _) => format!("共有の日報データ(Access)を開けません: {why}"),
        })
    }
}
