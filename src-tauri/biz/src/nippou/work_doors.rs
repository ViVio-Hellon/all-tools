//! 設定の画面の仕事のうち、直を開く・戻す・足すものと、小さな切り替え。元: `app/routes/settings.py` `services/backfill.py` `services/empty_pages.py`

use std::collections::BTreeSet;

use serde_json::{json, Value as J};

use super::calc_doors::FORMATS;
use super::doors::{refuse, refuse_at, say, Out, Req, Way};
use super::entry::around::Standing;
use super::entry::clock::date_text;
use super::entry::grid::{loose_int, Grid};
use super::entry::screen::{Recall, Screen};
use super::entry::split::{parse_factor, Factors};
use super::entry::times::shift_limit;
use super::entry_doors::{button, GRACE};
use super::front::{held, Nippou};
use super::lots::day_of;
use super::master_doors::word;
use super::removal::{contents, page_label};
use super::send::TABLES;
use super::settings_doors::SPLITS;
use super::shared_reports::{is_sqlite, table_name};
use super::shift::chosen;
use super::store::{page_text, Done, Key, PageKey, Store};
use super::work::Work;
use crate::connection::file_state;
use crate::http::Answer;
use crate::line_names::label;
use crate::log;
use crate::pyjson::{py_repr, text_or_empty, truthy};
use crate::pynum::{is_space, py_int, repr, strip, Value};
use crate::source_db::quote_identifier;

pub(super) const NAME: &str = "nippou.app.routes.settings";
const EMPTY: &str = "nippou.services.empty_pages";
const NOTE_MAX: usize = 60;

pub(super) const WAYS: &[Way] = &[
    ("POST", "/api/settings/admin", Nippou::admin_mode),
    ("POST", "/api/settings/recall", Nippou::recall),
    ("POST", "/api/settings/backfill", Nippou::backfill),
    ("POST", "/api/settings/back", Nippou::back_to_current),
    ("GET", "/api/settings/page", Nippou::page_state),
    ("POST", "/api/settings/page", Nippou::go_to_page),
    ("GET", "/api/settings/db-keys", |me, req| {
        let line = me.own_line();
        let keys = req.store()?.saved_keys((req.arg("all") != "1").then_some(line.as_str()))?;
        Ok(say(200, &json!({"line": line, "keys": keys})))
    }),
    ("GET", "/api/settings/empty-pages", |_, req| Ok(say(200, &empty_pages(req.store()?)?))),
    ("POST", "/api/settings/empty-pages/delete", Nippou::empty_page_delete),
    ("POST", "/api/settings/time-split", Nippou::time_split_save),
    ("POST", "/api/settings/time-split-factors", Nippou::factors_save),
    ("POST", "/api/settings/csv-maker", Nippou::csv_maker_save),
    ("POST", "/api/settings/csv-check", Nippou::csv_check_save),
    ("POST", "/api/settings/gw-record-format", Nippou::gw_format_save),
    ("POST", "/api/settings/restore-shift", Nippou::restore_shift),
];

/// 画面が送ってきた直
pub(super) fn shift_asked(req: &Req) -> Key {
    let body = req.body();
    let t = |n: &str| strip(&word(&body, n)).to_string();
    (t("report_date"), t("line"), t("shift"))
}
fn page_asked(req: &Req, plain: i64) -> i64 {
    req.body().get("page").and_then(loose_int).unwrap_or(plain)
}
pub(super) fn lacks((date, line, shift): &Key) -> bool {
    date.is_empty() || line.is_empty() || shift.is_empty()
}
fn on(req: &Req, name: &str) -> bool {
    req.body().get(name) == Some(&J::Bool(true))
}
fn not_remembered(what: &str, why: &str) -> String {
    let why = if why.is_empty() { String::new() } else { format!("({why})") };
    format!("設定ファイルに書けなかったので、{what}は変えていません{why}。少し待ってからもう一度押してください")
}
fn numbers(pages: &[i64]) -> String {
    pages.iter().map(i64::to_string).collect::<Vec<_>>().join("・")
}

/// 時計の直(報告日・直)
pub(super) fn clock_shift(work: &Work, store: &Store, now: chrono::NaiveDateTime) -> Done<(String, String)> {
    let (clock, day) = (work.clock(&store.shift_rows()?), work.day_shift());
    Ok((date_text(clock.today(now, day)), clock.now(now, day)))
}

pub(super) fn recall_info(r: &Recall) -> String {
    format!("呼出中: {} / {} / {} / ページ{}", r.date, label(&r.line, ""), r.shift, r.page)
}

/// 中身の無いページ
fn empty_pages(store: &Store) -> Done<J> {
    let mut found: Vec<(PageKey, J)> = Vec::new();
    for (key, worker, saved_at, synced) in store.all_heads()? {
        if contents(store.conn(), &key)?.1 {
            let note = if synced { "共有へ渡してあるので、ここからは消せません(手元だけ消すと、どちらが本当か分からなくなります)" } else { "" };
            let one = json!({"report_date": key.0, "line": key.1, "shift": key.2, "page": key.3, "worker": worker, "saved_at": saved_at, "synced": synced, "key_text": page_label(&key), "can_delete": !synced, "note": note});
            found.push((key, one));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let (count, free) = (found.len(), found.iter().filter(|f| f.1["can_delete"] == true).count());
    let (head, note) = if count == 0 {
        ("中身の無いページはありません".to_string(), "")
    } else {
        let more = if free < count { format!("(そのうち {free}枚 が消せます ── 残りは共有へ渡してあります)") } else { String::new() };
        (format!("中身の無いページが {count}枚 あります{more}"),
         "1行も打っていないページです(前のページから写った1行目の開始だけのページも含みます)。共有へ未送信に数えられ、直の終わりに「まだ共有へ渡していません」と出る元になります。打ってあるページはこの一覧に出ません。")
    };
    Ok(json!({"pages": found.into_iter().map(|f| f.1).collect::<Vec<_>>(), "count": count, "deletable": free, "headline": head, "note": note}))
}

/// 後日作成をしてよいか
#[derive(Default)]
struct Decision {
    page: i64,
    code: &'static str,
    message: String,
    caution: &'static str,
}

impl Decision {
    fn json(&self) -> J {
        json!({"ok": self.code.is_empty(), "page": self.page, "code": self.code, "message": self.message, "caution": self.caution})
    }
}

impl Nippou {
    /// 管理者モードでなければ、断りの答え
    pub(super) fn admin_only(&self, message: &str) -> Option<Answer> {
        (!held(&self.work).admin).then(|| refuse(403, "not_admin", message))
    }

    fn admin_mode(&self, req: &Req) -> Out {
        if !req.body().get("enable").is_some_and(truthy) {
            held(&self.work).admin = false;
            return Ok(say(200, &json!({"admin": false, "message": "管理者モードを解除しました"})));
        }
        if let Some(no) = self.key_asked(req, NAME, "管理者モード", "管理者モード") {
            return Ok(no);
        }
        held(&self.work).admin = true;
        button("admin_mode_on", "", "");
        Ok(say(200, &json!({"admin": true, "message": "管理者モードにしました"})))
    }

    // ---------------------------------------------------------------- 直を開く・戻る
    fn open_page(&self, key: &Key, page: i64) {
        let mut work = held(&self.work);
        work.recall = Recall { active: true, date: key.0.clone(), line: key.1.clone(), shift: key.2.clone(), page, was_current: false };
        work.line.clone_from(&key.1);
    }

    pub(super) fn recall(&self, req: &Req) -> Out {
        let (key, page, store) = (shift_asked(req), page_asked(req, 1), req.store()?);
        if lacks(&key) {
            return Ok(refuse(400, "empty", "呼び出す対象を選んでください"));
        }
        let (date, line, shift) = &key;
        let work = held(&self.work).clone();
        let (today, now) = clock_shift(&work, store, req.now)?;
        if (date, shift, line) != (&today, &now, &work.line) && !work.editor(&self.rights) {
            log::info(NAME, &format!("呼び出しを断りました: {date} {line} {shift}"));
            return Ok(refuse(403, "not_admin", "他の日・他の直・他のラインを開くには管理者モードが要ります(設定・管理者の「端末」で切り替えます)"));
        }
        if !store.page_numbers(&key)?.contains(&page) {
            return Ok(refuse(404, "not_found", "該当するデータがありません"));
        }
        self.open_page(&key, page);
        button("recall", line, &format!("{date}/{shift}/{page}"));
        Ok(say(200, &json!({"message": format!("{date} {} {shift} 第{page}ページ を開きました", label(line, "")), "next": "/"})))
    }

    /// 共有にある、その直のページ。確かめられなければ `None`
    fn shared_pages(&self, (date, line, shift): &Key) -> Option<BTreeSet<i64>> {
        let path = self.conf.access_db();
        if !is_sqlite(&path) {
            return None;
        }
        let read = || -> Result<BTreeSet<i64>, String> {
            let table = table_name(TABLES[0].1, line);
            if !file_state(&path).map_err(|e| e.to_string())? || !self.copier.list_tables(&path)?.contains(&table) {
                return Ok(BTreeSet::new());
            }
            let names: Vec<String> = self.copier.columns(&path, &table)?.iter().filter(|c| ["頁", "ページ"].contains(&c.as_str())).map(|c| quote_identifier(c)).collect();
            let page = match names.as_slice() {
                [] => quote_identifier("頁"),
                [one] => one.clone(),
                more => format!("COALESCE({})", more.join(", ")),
            };
            let sql = format!("SELECT {page} AS p FROM {} WHERE \"報告日\"=? AND \"ライン\"=? AND \"直\"=?", quote_identifier(&table));
            let rows = self.copier.read_query(&path, &sql, &[date.as_str().into(), line.as_str().into(), shift.as_str().into()])?;
            Ok(rows.iter().filter_map(|r| match r.get("p") {
                Value::Int(n) => Some(*n),
                Value::Float(f) => Some(f.trunc() as i64),
                Value::Text(t) => py_int(t),
                _ => None,
            }).collect())
        };
        read().inspect_err(|e| log::warn("nippou.services.backfill", &format!("共有の日報データを確かめられませんでした: {e}"))).ok()
    }

    fn may_backfill(&self, store: &Store, work: &Work, key: &Key, now: chrono::NaiveDateTime) -> Done<Decision> {
        let (date, line, shift) = key;
        let (clock, a) = (work.clock(&store.shift_rows()?), &work.anchor);
        let writing = a.filled() && (&a.date, &a.line, &a.shift) == (date, line, shift) && !Standing::of(a, &clock, now, GRACE).expired;
        let local = store.page_numbers(key)?;
        let (shared, what) = (if work.admin { self.shared_pages(key) } else { None }, format!("{date} {} {shift}", label(line, "")));
        let no = |code: &'static str, message: String| Ok(Decision { code, message, ..Decision::default() });
        if !work.admin {
            return no("not_admin", "過去の直を後から作るには管理者モードが要ります(設定・管理者の「端末」で切り替えます)。".into());
        }
        let Some(end) = day_of(date).and_then(|d| clock.end_at(shift, d)) else { return no("bad_key", format!("報告日・直が読めません: {what}")) };
        if now < end {
            return no("not_ended", format!("{what} はまだ終わっていない直です(終わり {})。いまの直・これからの直は、日報入力からふつうに打ってください。", end.format("%m/%d %H:%M")));
        }
        if writing {
            return no("writing_now", format!("{what} は、この端末でまだ打てる直です。日報入力から続けてください。"));
        }
        let elsewhere: Vec<i64> = shared.iter().flatten().copied().filter(|p| !local.contains(p)).collect();
        if !elsewhere.is_empty() {
            return no("in_shared", format!("{what} は、共有の日報データにページ{}が入っています(別のPCで打って送ったもの)。ここで作って送ると、共有のそのページを上書きします。打ったPCの「記録を見る」から呼び出して直してください。", numbers(&elsewhere)));
        }
        let page = local.iter().max().map_or(1, |p| p + 1);
        let message = if local.is_empty() {
            format!("{what} には保存が1ページもありません。第1ページを後から作ります。")
        } else {
            format!("{what} の第{page}ページを後から作ります(第{}ページは保存済み。続きのページとして足します)。", numbers(&local))
        };
        let caution = if shared.is_some() { "" } else { "共有の日報データを確かめられませんでした(Access か、届かない)。別のPCでこの直を打っていないことを確かめてから進めてください。" };
        Ok(Decision { page, code: "", message, caution })
    }

    fn backfill(&self, req: &Req) -> Out {
        let (key, body) = (shift_asked(req), req.body());
        if lacks(&key) {
            return Ok(refuse(400, "empty", "作る直(報告日・ライン・直)を選んでください"));
        }
        let work = held(&self.work).clone();
        let decided = self.may_backfill(req.store()?, &work, &key, req.now)?;
        let told = decided.json();
        if !decided.code.is_empty() {
            let status = if decided.code == "not_admin" { 403 } else { 409 };
            return Ok(say(status, &json!({"error": {"code": decided.code, "message": decided.message}, "decision": told})));
        }
        if body.get("dry_run").is_some_and(truthy) {
            return Ok(say(200, &json!({"decision": told})));
        }
        let ((date, line, shift), page) = (&key, decided.page);
        let note: String = word(&body, "note").split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().take(NOTE_MAX).collect();
        self.desk.hand("backfill", json!({"date": date, "line": line, "shift": shift, "page": page, "terminal": self.desk.pc, "note": note}))?;
        self.open_page(&key, page);
        button("backfill", line, &format!("{date}/{shift}/{page}"));
        log::info(NAME, &format!("後日作成を始めました: {date} {line} {shift} 第{page}ページ"));
        let message = format!("{date} {} {shift} の第{page}ページを開きました ── 作業者を選んで打ち、「保存(確定)」でこの直のぶんとして入ります", label(line, ""));
        Ok(say(200, &json!({"message": message, "decision": told, "next": "/"})))
    }

    /// 呼び出した紙に、画面の中身を保存する。保存したら true
    fn save_recalled(&self, store: &Store, work: &Work, payload: &J) -> Done<bool> {
        let r = &work.recall;
        let (mut grid, key) = (Grid::parse(payload), (r.date.clone(), r.line.clone(), r.shift.clone()));
        if !grid.has_anything() && !store.page_numbers(&key)?.contains(&r.page) {
            return Ok(false);
        }
        let times: Vec<(String, String, String)> = chosen(&store.shift_rows()?, "").into_iter().map(|(k, row)| (k.into(), row.start.clone(), row.end.clone())).collect();
        grid.recalculate(shift_limit(&times, &key.2, work.editor(&self.rights))).map_err(|e| format!("計算できません: {e:?}"))?;
        self.desk.save_grid(&key, r.page, &grid, None, true).map(|_| true)
    }

    fn back_to_current(&self, req: &Req) -> Out {
        let (store, work) = (req.store()?, held(&self.work).clone());
        let r = &work.recall;
        let (key, page) = ((r.date.clone(), r.line.clone(), r.shift.clone()), r.page);
        let (mut saved, mut moved, mut notes) = (false, None, Vec::new());
        if r.active {
            let (today, now) = clock_shift(&work, store, req.now)?;
            let payload = J::Object(req.body());
            if truthy(&payload["rows"]) {
                let given = self.given(payload.clone());
                moved = Screen::new(store, &given, req.now)?.mismatch()?;
                match &moved {
                    Some(m) => log::warn(NAME, &format!("画面のページと呼び出した紙が違うので、戻る前の保存をしませんでした {} → {}", py_repr(&m["opened"]), py_repr(&m["target"]))),
                    None => saved = self.save_recalled(store, &work, &payload).unwrap_or_else(|e| {
                        log::error(NAME, &format!("戻る前の保存に失敗しました key={}\n{e}", page_text(&(key.0.clone(), key.1.clone(), key.2.clone(), page))));
                        false
                    }),
                }
            }
            if (&key.0, &key.2, &key.1) != (&today, &now, &work.terminal_line) {
                notes = self.desk.settle(std::slice::from_ref(&key), false).unwrap_or_else(|e| {
                    log::error(NAME, &format!("呼び出して直した直を揃えられませんでした ({}, {}, {})\n{e}", key.0, key.1, key.2));
                    Vec::new()
                });
            }
        }
        {
            let mut work = held(&self.work);
            work.return_to_terminal();
            work.recall = Recall::default();
        }
        button("back_to_current", "", "");
        let shown = notes.iter().filter(|n| !n.contains("書き直しました")).map(String::as_str);
        let first = if saved { "直した内容を保存して、いまの直に戻りました" } else { "いまの直に戻りました" };
        let message = if moved.is_some() {
            "いまの直に戻りました。画面のページと呼び出した紙が違ったので、画面の中身は保存していません".into()
        } else {
            std::iter::once(first).chain(shown).collect::<Vec<_>>().join("\n")
        };
        Ok(say(200, &json!({"message": message, "saved": saved, "next": "/", "page_moved": moved, "settled": notes})))
    }

    fn page_state(&self, req: &Req) -> Out {
        let (store, work) = (req.store()?, held(&self.work).clone());
        let (date, shift) = clock_shift(&work, store, req.now)?;
        let pages = store.page_numbers(&(date.clone(), work.line.clone(), shift.clone()))?;
        let most = pages.last().copied().unwrap_or(0);
        let now = (if work.recall.active { work.recall.page } else { most }).clamp(1, most.max(1));
        let (status, note, enabled) = if shift.is_empty() || work.line.is_empty() {
            ("現在: 判定不可".to_string(), "", false)
        } else if most == 0 {
            (format!("当直: {date} {shift} / 保存データなし"), "この直はまだ保存されていないので、移れるページがありません。", false)
        } else {
            (format!("当直: {date} {shift} / 最新: ページ{most} / 保存済み: ページ1-{most}"), if most > 1 { "" } else { "この直はまだ1ページだけです" }, true)
        };
        let (most, now) = if enabled { (most, now) } else { (1, 1) };
        Ok(say(200, &json!({"enabled": enabled, "min": 1, "max": most, "current": now, "status": status, "note": note, "recalling": enabled && work.recall.active, "pages": pages})))
    }

    fn go_to_page(&self, req: &Req) -> Out {
        let page = page_asked(req, 0);
        if page < 1 {
            return Ok(refuse_at(400, "bad_page", "ページを選んでください", "page"));
        }
        let (store, line) = (req.store()?, self.own_line());
        let (date, shift) = clock_shift(&held(&self.work).clone(), store, req.now)?;
        if shift.is_empty() {
            return Ok(refuse(422, "no_shift", "直が判定できないためページを切り替えられません"));
        }
        if !store.page_numbers(&(date.clone(), line.clone(), shift.clone()))?.contains(&page) {
            return Ok(refuse(404, "not_found", &format!("ページ{page} のデータがありません")));
        }
        held(&self.work).recall = Recall { active: true, date, line: line.clone(), shift, page, was_current: true };
        button("edit_page", &line, &page.to_string());
        Ok(say(200, &json!({"message": format!("第{page}ページを開きました"), "page": page, "next": "/"})))
    }

    fn restore_shift(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("当直の復旧は管理者モードでのみ可能です") {
            return Ok(no);
        }
        let ((date, line, shift), store) = (shift_asked(req), req.store()?);
        let (today, now) = clock_shift(&held(&self.work).clone(), store, req.now)?;
        let or = |v: String, plain: String| if v.is_empty() { plain } else { v };
        let key = (or(date, today), or(line, self.own_line()), or(shift, now));
        if lacks(&key) {
            return Ok(refuse(422, "no_shift", "直またはラインが未確定のため復旧できません"));
        }
        let pages = store.page_numbers(&key)?.iter().filter(|p| **p >= 1).count();
        if pages == 0 {
            return Ok(refuse(404, "not_found", "DBにその当直のデータがありません"));
        }
        let kept = self.desk.keep_paper(&key);
        let list = |n: &str| kept[n].as_array().cloned().unwrap_or_default();
        let mut files = list("files");
        files.extend(list("errors").iter().map(|e| json!(format!("(出力できませんでした: {})", text_or_empty(e)))));
        button("restore_shift", &key.1, &format!("{}/{}/{pages}ページ", key.0, key.2));
        Ok(say(200, &json!({"pages": pages, "files": files, "message": format!("DBから復元しました({pages}ページ)。続けて「再計算」「保存」で反映してください。")})))
    }

    // ---------------------------------------------------------------- 中身の無いページ
    fn empty_page_delete(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("紙を消すのは管理者モードでのみ可能です") {
            return Ok(no);
        }
        let (shift, page, store) = (shift_asked(req), page_asked(req, 0), req.store()?);
        if lacks(&shift) || page <= 0 {
            return Ok(refuse(400, "bad_input", "どの紙を消すのかを指定してください"));
        }
        button("empty_page_delete", &shift.1, &format!("{}/{}/{page}", shift.0, shift.2));
        let (removed, message) = self.drop_empty(store, &shift, page)?;
        let mut body = empty_pages(store)?;
        (body["message"], body["removed"]) = (message.into(), removed.into());
        Ok(say(if removed { 200 } else { 422 }, &body))
    }
    fn drop_empty(&self, store: &Store, shift: &Key, page: i64) -> Done<(bool, String)> {
        let key: PageKey = (shift.0.clone(), shift.1.clone(), shift.2.clone(), page);
        let (name, gone) = (page_label(&key), format!("{} は見つかりません(もう消えています)", page_label(&key)));
        let Some(head) = store.all_heads()?.into_iter().find(|h| h.0 == key) else { return Ok((false, gone)) };
        if !contents(store.conn(), &key)?.1 {
            log::info(EMPTY, &format!("打ってある紙なので消しません key={name}"));
            return Ok((false, format!("{name} には打ってあるものがあります。中身の無いページだけを消せます")));
        }
        if head.3 {
            log::info(EMPTY, &format!("共有へ渡してあるので消しません key={name}"));
            return Ok((false, format!("{name} は共有へ渡してあるので、ここからは消せません(手元だけ消すと、どちらが本当か分からなくなります)")));
        }
        if !self.desk.delete_page(&key)? {
            return Ok((false, gone));
        }
        match self.desk.settle(std::slice::from_ref(shift), false) {
            Ok(notes) => notes.iter().for_each(|n| log::info(EMPTY, &format!("中身の無いページを消したあと: {n}"))),
            Err(e) => log::error(EMPTY, &format!("消したあとの集計の作り直しでエラー key={name}\n{e}")),
        }
        log::info(EMPTY, &format!("中身の無い紙を消しました key={name}"));
        Ok((true, format!("{name} を消しました")))
    }

    // ---------------------------------------------------------------- 小さな切り替え
    fn time_split_save(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("「時間を割り振る」のオン・オフは管理者モードでのみ変えられます") {
            return Ok(no);
        }
        let (enabled, asked) = (on(req, "enabled"), req.body().get("which").map_or_else(String::new, text_or_empty));
        let which = strip(&asked);
        let picked: Vec<_> = SPLITS.iter().filter(|s| which.is_empty() || s.1 == which).collect();
        if picked.is_empty() {
            return Ok(refuse_at(400, "bad_input", "どのボタンかが分かりません", "which"));
        }
        let values: Vec<(&str, J)> = picked.iter().map(|s| (if s.0 { "time_split_lot_enabled" } else { "time_split_shift_enabled" }, enabled.into())).collect();
        let kept = self.conf.try_keep(&values);
        let names = format!("「{}」", picked.iter().map(|s| s.2).collect::<Vec<_>>().join("」「"));
        let tail = if which.is_empty() { String::new() } else { format!("_{which}") };
        button(&format!("time_split_{}{tail}", if enabled { "on" } else { "off" }), &self.own_line(), "");
        let message = match &kept {
            Err(why) => not_remembered(&names, why),
            Ok(()) if enabled => format!("日報入力に{names}を出します"),
            Ok(()) => format!("日報入力の{names}を出さないようにしました"),
        };
        Ok(say(200, &json!({"enabled": picked.iter().all(|s| self.time_split(s.0)), "buttons": self.split_buttons(), "remembered": kept.is_ok(), "message": message})))
    }

    fn factors_save(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("割り振りの倍率は管理者モードでのみ変えられます") {
            return Ok(no);
        }
        let (body, mut values, mut extra) = (req.body(), serde_json::Map::new(), Vec::new());
        for (key, name) in [("ex", "EX"), ("setup", "段取り(ロットの変わり目)"), ("vc", "VC交換")] {
            let Some(got) = body.get(key).and_then(parse_factor) else {
                return Ok(refuse_at(400, "bad_factor", &format!("{name}の倍率は 1〜5 の数で入れてください"), key));
            };
            values.insert(key.into(), got.float().into());
            extra.push(format!("{key}={}", repr(got.float())));
        }
        let kept = self.conf.try_keep(&[("time_split_factors", J::Object(values))]);
        button("time_split_factors", &self.own_line(), &extra.join(" "));
        let message = kept.as_ref().err().map_or_else(|| "割り振りの倍率を変えました".into(), |why| not_remembered("割り振りの倍率", why));
        let now = Factors::read(&self.conf.get("time_split_factors").unwrap_or(J::Null)).json();
        Ok(say(200, &json!({"factors": now, "remembered": kept.is_ok(), "message": message})))
    }

    /// 覚えておくだけ。Python の処理に戻したときに効く
    fn csv_maker_save(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("集計CSVの作り方は管理者モードでのみ変えられます") {
            return Ok(no);
        }
        let body = req.body();
        let (wanted, name) = match body.get("maker").and_then(J::as_str) {
            Some("rust") => ("rust", "新しい作り方(Rust)"),
            Some("python") => ("python", "前の作り方(Python)"),
            _ => return Ok(refuse(400, "bad_value", "集計CSVの作り方を選んでください")),
        };
        let kept = self.conf.try_keep(&[("csv_maker", wanted.into())]);
        button(&format!("csv_maker_{wanted}"), &self.own_line(), "");
        let message = kept.as_ref().err().map_or_else(|| format!("集計CSVは、次に書くときから{name}で作ります"), |why| not_remembered("集計CSVの作り方", why));
        Ok(say(200, &json!({"maker": self.csv_maker()["chosen"], "remembered": kept.is_ok(), "message": message})))
    }

    fn csv_check_save(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("集計CSVを裏で比べるかは管理者モードでのみ変えられます") {
            return Ok(no);
        }
        let wanted = on(req, "enabled");
        let kept = self.conf.try_keep(&[("csv_check_enabled", wanted.into())]);
        button(if wanted { "csv_check_on" } else { "csv_check_off" }, &self.own_line(), "");
        let message = match &kept {
            Err(why) => not_remembered("集計CSVを裏で比べるか", why),
            Ok(()) if wanted => "集計CSVを裏で比べます".into(),
            Ok(()) => "集計CSVを裏で比べるのをやめました(集計CSVはいままでどおり書きます)".into(),
        };
        Ok(say(200, &json!({"enabled": self.csv_check()["enabled"], "remembered": kept.is_ok(), "message": message})))
    }

    fn gw_format_save(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("GW計算の記録の形式は管理者モードでのみ変えられます") {
            return Ok(no);
        }
        let asked = strip(&word(&req.body(), "format")).to_lowercase();
        let Some((key, name)) = FORMATS.iter().find(|f| f.0 == asked) else {
            return Ok(refuse_at(400, "bad_format", "形式は CSV・JSON Lines・両方 から選んでください", "format"));
        };
        let kept = self.conf.try_keep(&[("gw_record_format", (*key).into())]);
        button("gw_record_format", &self.own_line(), key);
        let message = kept.as_ref().err().map_or_else(|| format!("GW計算の記録を「{name}」で残します"), |why| not_remembered("GW計算の記録の形式", why));
        let now = self.gw_format();
        Ok(say(200, &json!({"format": now.0, "name": now.1, "remembered": kept.is_ok(), "message": message})))
    }
}
