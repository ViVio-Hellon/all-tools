//! 「記録を見る」。一覧・下見・印刷用HTML・控えから開く・集計CSV との見比べ・ロットを探す。元: `app/routes/printing.py` `presenters/lot_search.py`

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value as J};

use super::agg_doors::{cannot_write, month_start, safe_name, write_table, SHARED};
use super::doors::{refuse, refuse_at, say, Out, Req, Way};
use super::entry::around::backfill_text;
use super::entry::checks;
use super::entry::clock::order;
use super::entry::grid::loose_int;
use super::entry_doors::{button, TEXTS};
use super::front::{held, Nippou};
use super::lots::{self, day_of, known, RECALL_BACKUP, RECALL_LOCAL};
use super::shift::{shift_name, BASE};
use super::store::{Done, Key, Store};
use super::work_doors::{clock_shift, lacks, recall_info, shift_asked};
use super::{paper, text};
use crate::http::{redirect, Answer};
use crate::line_names::{label, DEFINITIONS};
use crate::log;
use crate::pyjson::truthy;
use crate::pynum::{py_int, strip};
use crate::pystr::html_escape;

const NAME: &str = "nippou.app.routes.printing";
const RECENT: usize = 20;
const SHELF: usize = 60;
const CHECKS: usize = 60;
const LOTS: usize = 200;
const MONTHS: usize = 3;

pub(super) const WAYS: &[Way] = &[
    ("GET", "/print", |_, _| Ok(redirect("/records"))),
    ("GET", "/records", Nippou::records_page),
    ("POST", "/api/print/load", Nippou::print_load),
    ("GET", "/report/nippou", Nippou::print_report),
    ("GET", "/api/records/backup", Nippou::shelf),
    ("POST", "/api/records/backup/open", Nippou::shelf_open),
    ("POST", "/api/records/csv-check", Nippou::csv_reflected),
    ("POST", "/api/records/lot-search", Nippou::lot_search),
    ("POST", "/api/records/lot-search/csv", Nippou::lot_search_csv),
];

fn missing_text(why: &str) -> String {
    let why = if why.is_empty() { String::new() } else { format!("({why}、共有からは読めませんでした)") };
    format!("該当するデータが見つかりません。{why}")
}

fn missing((date, line, shift): &Key, why: &str) -> Answer {
    log::info(NAME, &format!("印刷用HTML: 該当なし {date}/{line}/{shift}"));
    let mut a = Answer::html(format!("<!doctype html><meta charset='utf-8'><p style='font-family:sans-serif;padding:40px'>{}</p>", html_escape(&missing_text(why))));
    a.status = 404;
    a
}

impl Nippou {
    /// 控えを読んでよいか
    fn may_read(&self, line: &str) -> bool {
        let work = held(&self.work);
        !line.is_empty() && (line == work.terminal_line || work.editor(&self.rights))
    }
    fn shared_place(&self) -> J {
        let shown = self.conf.access_db().display().to_string();
        json!({"places": [&shown], "shown": shown, "header": "T_日報ヘッダー_{line}", "detail": "T_日報明細_{line}", "seconds": SHARED.0, "cap": SHARED.1})
    }
    /// 手元に無いときに読む所
    fn others(&self, line: &str) -> J {
        let backup = if self.may_read(line) { vec![self.desk.backup_path(line).display().to_string()] } else { vec![] };
        json!({"backup": backup, "shared": self.shared_place()})
    }

    // ---------------------------------------------------------------- 一覧
    fn backup_view(&self) -> J {
        if !self.editor() {
            return json!({"shown": false});
        }
        let (lines, own) = (self.desk.backup_lines(), held(&self.work).terminal_line.clone());
        let first = if lines.contains(&own) { own } else { lines.first().cloned().unwrap_or_default() };
        json!({"shown": true, "lines": lines, "line": first, "reachable": self.desk.reachable(), "root": self.conf.backup_root().display().to_string(), "administrator": self.rights.is_admin()})
    }

    /// どのラインの保存を並べるか
    fn saved_line(&self, store: &Store, asked: &str) -> Done<J> {
        let own = held(&self.work).terminal_line.clone();
        if !self.editor() {
            return Ok(json!({"shown": false, "line": own, "own": own, "lines": [], "unsent": []}));
        }
        let mut have: BTreeSet<String> = store.all_heads()?.into_iter().map(|h| h.0 .1).filter(|l| !l.is_empty()).collect();
        let mut pending: BTreeMap<String, usize> = BTreeMap::new();
        for key in store.unsent_shifts()?.into_iter().collect::<BTreeSet<_>>() {
            *pending.entry(key.1).or_default() += 1;
        }
        have.insert(own.clone());
        let mut lines: Vec<String> = DEFINITIONS.iter().map(|d| d.official.to_string()).filter(|l| have.contains(l)).collect();
        lines.extend(have.into_iter().filter(|l| DEFINITIONS.iter().all(|d| d.official != l)));
        let mut work = held(&self.work);
        if lines.iter().any(|l| l == strip(asked)) {
            work.records_line = strip(asked).into();
        }
        let line = if lines.contains(&work.records_line) { work.records_line.clone() } else { own.clone() };
        let all: Vec<J> = lines.iter().map(|l| json!({"code": l, "label": format!("{}{}", label(l, ""), pending.get(l).map_or_else(String::new, |n| format!("(未送信 {n}直)")))})).collect();
        let unsent: Vec<String> = lines.iter().filter(|l| **l != line).filter_map(|l| Some(format!("{} {}直", label(l, ""), pending.get(l)?))).collect();
        Ok(json!({"shown": true, "line": line, "own": own, "lines": all, "unsent": unsent}))
    }

    /// 保存した直の並びに、印と、直すところを付ける
    fn recent_shifts(&self, req: &Req, line: &str) -> Done<Vec<J>> {
        let store = req.store()?;
        let mut rows = paper::answer(&json!({"act": "recent", "places": self.desk.places(), "line": line, "most": RECENT}))?["view"].take();
        let work = held(&self.work).clone();
        let ((today, now), tests, codes) = (clock_shift(&work, store, req.now)?, store.test_shifts()?, self.desk.stop_codes());
        for row in rows.as_array_mut().into_iter().flatten() {
            let key: Key = (text(row, "report_date").into(), text(row, "line").into(), text(row, "shift").into());
            let own = (&key.0, &key.1, &key.2) == (&today, &work.line, &now);
            let mut stamps = Vec::new();
            for page in row["pages"].as_array().into_iter().flatten().filter_map(J::as_i64) {
                if let Some([opened, terminal, note]) = store.backfill_of(&(key.0.clone(), key.1.clone(), key.2.clone(), page))? {
                    stamps.push(format!("ページ{page}: {}", backfill_text(&opened, &terminal, &note)));
                }
            }
            let found = checks::run(store, &checks::Ask { key: key.clone(), codes: codes.clone(), admin: work.admin, skip: false, screen: None }).map(|r| r.findings).unwrap_or_else(|e| {
                log::error(NAME, &format!("一覧の確認に失敗しました: {} {} {}\n{e}", key.0, key.1, key.2));
                vec![]
            });
            let (later, problems): (Vec<_>, Vec<_>) = found.iter().partition(|f| own && f.at_shift_end());
            let words = |all: Vec<&checks::Finding>| all.iter().map(|f| if f.page != 0 && f.row != 0 { format!("{}ページ {}行目 {}", f.page, f.row, f.message) } else { f.message.clone() }).collect::<Vec<_>>();
            (row["test"], row["own"], row["backfill"]) = (tests.contains(&key).into(), own.into(), stamps.join(" / ").into());
            row["recall_path"] = (if key.1 == work.terminal_line { RECALL_LOCAL } else { RECALL_BACKUP }).into();
            row["date_key"] = day_of(&key.0).map_or_else(|| key.0.clone(), |d| d.to_string()).into();
            (row["problems"], row["later"]) = (json!(words(problems)), json!(words(later)));
        }
        Ok(rows.as_array().cloned().unwrap_or_default())
    }

    fn records_page(&self, req: &Req) -> Out {
        let (recall, day) = { let w = held(&self.work); (w.recall.clone(), w.day_shift()) };
        let (store, now) = (req.store()?, self.current(req)?);
        let (date, line, shift) = &now.key;
        let note = if recall.active { format!("{} を開いています。この画面の初期値も、その過去データです。", recall_info(&recall)) } else { String::new() };
        let saved = store.page_numbers(&now.key)?;
        let saved_line = self.saved_line(store, req.arg("line"))?;
        let recent = self.recent_shifts(req, text(&saved_line, "line"))?;
        let extras: BTreeSet<_> = store.shift_rows()?.iter().filter(|r| BASE.iter().all(|b| b.0 != r.key)).map(|r| order(&shift_name(&r.key))).collect();
        let shifts: Vec<String> = BASE.iter().map(|b| b.1.to_string()).chain(extras.into_iter().map(|e| e.1).filter(|n| BASE.iter().all(|b| b.1 != n))).collect();
        let today = self.business_day(req)?;
        let first = (1..MONTHS).fold(month_start(today), |d, _| month_start(d - chrono::TimeDelta::days(1)));
        let own = self.own_line();
        let lines: Vec<J> = known(&own).iter().map(|l| json!({"code": l, "label": label(l, "")})).chain([json!({"code": "*", "label": "全ライン"})]).collect();
        let attrs: Map<String, J> = TEXTS["input_attrs"]["LOT"].as_array().into_iter().flatten().map(|p| (crate::pyjson::py_str(&p[0]), p[1].clone())).collect();
        let more = json!({
            "flow": self.flow_now(req, &now.key, now.clock.minutes_left(req.now, day), recall.active)?, "lines": DEFINITIONS.iter().map(|d| d.official).collect::<Vec<_>>(), "shifts": shifts, "recall_note": note, "admin": self.editor(), "backup": self.backup_view(),
            "lot": {"start": first.to_string(), "end": today.to_string(), "limit": LOTS, "months": MONTHS, "line": own, "lines": lines, "attrs": attrs}, "out_dir": self.out_dir(),
            "current": {"report_date": date, "line": line, "shift": shift, "pages": saved}, "default": {"report_date": date, "line": line, "shift": shift, "page": saved.first().unwrap_or(&1)}, "recent": recent, "saved_line": saved_line,
        });
        self.page(req, "records.html", "records", self.ribbon(req)?, more)
    }

    // ---------------------------------------------------------------- 下見と紙
    fn print_load(&self, req: &Req) -> Out {
        let (key, page) = (shift_asked(req), req.body().get("page").and_then(loose_int).unwrap_or(1).max(1));
        if lacks(&key) {
            return Ok(refuse(400, "empty", "報告日・ライン・直を指定してください"));
        }
        let mut given = self.others(&key.1);
        for (name, v) in [("act", json!("preview")), ("places", self.desk.places()), ("report_date", json!(key.0)), ("line", json!(key.1)), ("shift", json!(key.2)), ("page", json!(page))] {
            given[name] = v;
        }
        let mut got = paper::answer(&given)?["view"].take();
        if let Some(why) = got["message"]["missing"].as_str() {
            got["message"] = missing_text(why).into();
        }
        Ok(say(200, &got))
    }

    fn print_report(&self, req: &Req) -> Out {
        let t = |name: &str| strip(req.arg(name)).to_string();
        let (key, all) = ((t("report_date"), t("line"), t("shift")), t("page").to_lowercase() == "all");
        let page = py_int(&t("page")).unwrap_or(1).max(1);
        let mut given = self.others(&key.1);
        given["page"] = if all { J::Null } else { page.into() };
        given["save"] = if t("save") == "1" { self.conf.report_dir().display().to_string() } else { String::new() }.into();
        given["press"] = true.into();
        let got = self.desk.paper("report", &key, given)?;
        let Some(html) = got["html"].as_str() else { return Ok(missing(&key, text(&got, "missing"))) };
        Ok(Answer::html(html.into()))
    }

    // ---------------------------------------------------------------- 控え
    fn shelf(&self, req: &Req) -> Out {
        let line = strip(req.arg("line")).to_string();
        if !self.may_read(&line) {
            return Ok(refuse(403, "not_admin", "ほかのラインの控えを見るには、アクセス権限の表で Administrator のPCか、管理者モードが要ります"));
        }
        let path = self.desk.backup_path(&line).display().to_string();
        let mut shifts = match self.desk.backup_shifts(&line, SHELF) {
            Ok(found) => found,
            Err(why) => {
                log::error(NAME, &format!("{line} の控えを開けませんでした: {path}\n{why}"));
                return Ok(refuse(500, "backup_unreadable", &format!("{} の控えのファイルを開けませんでした({path})。参照設定の「日報入力データの控えの置き場所」の場所に届くか(共有フォルダに入れるか)、そのファイルがほかで開かれたままになっていないかを確かめてください。(詳しく: {why})", label(&line, ""))));
            }
        };
        let store = req.store()?;
        for s in &mut shifts {
            s["in_local"] = store.has_shift(text(s, "report_date"), text(s, "line"), text(s, "shift"))?.into();
        }
        Ok(say(200, &json!({"line": line, "shifts": shifts, "path": path, "reachable": self.desk.reachable()})))
    }

    fn shelf_open(&self, req: &Req) -> Out {
        let key = shift_asked(req);
        let (date, line, shift) = &key;
        if lacks(&key) {
            return Ok(refuse(400, "empty", "呼び出す直を選んでください"));
        }
        if !self.editor() {
            return Ok(refuse(403, "not_admin", "ほかのPCの日報を直すには、アクセス権限の表で Administrator のPCか、管理者モードが要ります"));
        }
        match self.desk.import_shift(&key) {
            Err(why) => {
                log::error(NAME, &format!("控えから手元へ入れられませんでした {date}/{line}/{shift}\n{why}"));
                Ok(refuse(500, "backup_import_failed", &format!("控えから入れられませんでした: {why}")))
            }
            Ok(got) if !got.error.is_empty() => Ok(refuse(404, "backup_missing", &got.error)),
            Ok(got) => {
                button("backup_open", line, &format!("{date}/{shift} 入れた{}ページ", got.pulled));
                self.recall(req)
            }
        }
    }

    // ---------------------------------------------------------------- 集計CSV との見比べ
    fn csv_reflected(&self, req: &Req) -> Out {
        let mut keys: Vec<Key> = Vec::new();
        for item in req.body().get("keys").and_then(J::as_array).into_iter().flatten().filter(|i| i.is_object()) {
            let t = |name: &str| item.get(name).map_or_else(String::new, |v| strip(&crate::pyjson::py_str(v)).into());
            let key = (t("report_date"), t("line"), t("shift"));
            if !lacks(&key) && !keys.contains(&key) {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return Ok(refuse(400, "empty", "確かめる直を選んでください"));
        }
        keys.truncate(CHECKS);
        Ok(say(200, &json!({"results": self.desk.csv_reflection(req.store()?, &keys), "dir": self.conf.report_dir().display().to_string()})))
    }

    // ---------------------------------------------------------------- ロットを探す
    fn lots_found(&self, req: &Req) -> Done<Result<J, Answer>> {
        let (own, editor) = (self.own_line(), self.editor());
        let backups: Map<String, J> = known(&own).into_iter().filter(|l| editor && *l != own).map(|l| { let at = self.desk.backup_path(&l).display().to_string(); (l, json!({"places": [at]})) }).collect();
        let mut got = lots::search(&json!({"places": self.desk.places(), "payload": req.body(), "own_line": own, "editor": editor, "most": LOTS, "shared": self.shared_place(), "backups": backups}), req.now)?;
        let no = &got["refused"];
        Ok(if no.is_null() { Ok(got["view"].take()) } else { Err(refuse_at(no["status"].as_u64().unwrap_or(422) as u16, "bad_condition", text(no, "message"), text(no, "field"))) })
    }

    fn lot_search(&self, req: &Req) -> Out {
        Ok(match self.lots_found(req)? {
            Err(no) => no,
            Ok(v) => {
                button("lot_search", text(&v, "line_label"), &format!("{} {}~{} {}行 共有:{}", text(&v, "lot"), text(&v, "start"), text(&v, "end"), v["total"], text(&v, "shared")));
                say(200, &v)
            }
        })
    }

    fn lot_search_csv(&self, req: &Req) -> Out {
        let v = match self.lots_found(req)? {
            Ok(v) => v,
            Err(no) => return Ok(no),
        };
        if v["total"] == 0 {
            return Ok(say(200, &json!({"file": "", "message": "当たった行が無いので、CSVは書きませんでした"})));
        }
        let (lot, start, end, line) = (text(&v, "lot"), text(&v, "start"), text(&v, "end"), text(&v, "line_label"));
        let out = self.conf.report_dir().join(format!("ロットを探す_{}_{start}_{end}_{}.csv", safe_name(lot, "-", 80), safe_name(line, "Unknown", 80)));
        let mut message = match write_table(&v["table"], &out) {
            Ok(message) => message,
            Err(why) => return Ok(cannot_write(NAME, "ロットを探すのCSVを書けませんでした", &why)),
        };
        let count = v["table"]["rows"].as_array().map_or(0, Vec::len);
        button("lot_search_csv", line, &format!("{lot} {start}~{end} {count}行"));
        if !text(&v, "notice").is_empty() {
            message += &format!("\n{}", text(&v, "notice"));
        }
        if truthy(&v["too_many"]) {
            message += &format!("\n(当たった {}行のうち、画面と同じ先の {count}行です。ロット№の桁を増やすか、期間を絞ってください)", v["total"]);
        }
        Ok(say(200, &json!({"file": out.display().to_string(), "message": message})))
    }
}
