//! 集計管理・標準作業時間の道。元: `app/routes/agg.py` `app/routes/standard_time.py`

use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeDelta};
use serde_json::{json, Map, Value as J};

use super::doors::{refuse, refuse_at, say, Out, Req, Way};
use super::entry::screen::Screen;
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::standard::{overrun_rule, POWER_GROUPS};
use super::store::Done;
use super::{line_view, push_log, standard_guide, standard_view, text, view};
use crate::http::Answer;
use crate::kanban::stats::csv_text;
use crate::line_names::label;
use crate::log;
use crate::pyjson::{py_str, truthy};
use crate::pynum::strip;
use crate::pyos;
use crate::pytime::iso_date;

const AGG: &str = "nippou.app.routes.agg";
const STANDARD: &str = "nippou.app.routes.standard_time";
const VIEW: &str = "nippou.services.line_view";
const STAFF: &str = "nippou.services.exe_view";
const EVERY_LINE: &str = "全ライン";
/// 共有の記録を待つ秒数と、読む直の上限
pub(super) const SHARED: (f64, u64) = (8.0, 2000);
/// 集計の前に見る日数(前の日から続くロットのため)
const LOOK_BACK: TimeDelta = TimeDelta::days(2);

const BAD_DATE: &str = "日付は yyyy-mm-dd の形式で入れてください";
const BAD_RANGE: &str = "開始日は終了日以前にしてください";
const NOT_ADMIN: &str = "この表は管理者だけが見られます(管理者モードか、アクセス権限の表で Administrator の PC)";

/// (鍵, 名前, 説明)
const TABS: [(&str, &str, &str); 5] = [
    ("standards", "標準(条件×班)", "同じ条件・同じ班の、ふつうのペースの作業時間"), ("works", "同条件の作業", "同じ条件の作業を1件ずつ、作業時間と標準との差つきで"), ("power", "梱包力", "標準を 100 とした梱包の速さ"),
    ("guide", "考え方と計算", "標準作業時間と梱包力の考え方・計算のしかた・根拠"), ("backfill", "過去ぶんを入れる", "この端末の集計から、期間を指定して入れる"),
];
const POWER_LEAD: &str = "標準(全班の中央値)を 100 とした梱包の速さ。120 なら標準の1.2倍";
const POWER_DEFINITION: &str = "梱包力 = 標準人分の合計 ÷ 実人分の合計 × 100\n標準人分 = 標準(人分/梱包) × 梱包数、実人分 = 作業時間 × 作業人数\n標準がまだ無い・「仮」(3件未満)の条件の作業は比べません";

pub(super) const WAYS: &[Way] = &[
    ("GET", "/agg", Nippou::agg_page),
    ("POST", "/api/agg/tables", Nippou::agg_tables),
    ("POST", "/api/agg/csv", Nippou::agg_csv),
    ("POST", "/api/agg/push-log", |me, req| Ok(me.pushes(req)?.map_or_else(|no| no, |(_, v)| say(200, &v)))),
    ("POST", "/api/agg/push-log/csv", Nippou::push_log_csv),
    ("POST", "/api/agg/code99", |me, req| {
        Ok(me.code99(req)?.map_or_else(|no| no, |v| {
            button("agg_code99", text(&v, "line"), &format!("{}~{}", text(&v, "start"), text(&v, "end")));
            say(200, &v)
        }))
    }),
    ("POST", "/api/agg/code99/csv", Nippou::code99_csv),
    ("GET", "/standard-time", Nippou::standard_page),
    ("POST", "/api/standard-time/standards", |me, req| me.timed(req, "standard", false)),
    ("POST", "/api/standard-time/standards/csv", |me, req| me.timed(req, "standard", true)),
    ("POST", "/api/standard-time/works", |me, req| me.timed(req, "works", false)),
    ("POST", "/api/standard-time/works/csv", |me, req| me.timed(req, "works", true)),
    ("POST", "/api/standard-time/power", |me, req| me.timed(req, "power", false)),
    ("POST", "/api/standard-time/power/csv", |me, req| me.timed(req, "power", true)),
    ("POST", "/api/standard-time/backfill", Nippou::standard_backfill),
];

/// 見せられないわけ
pub(super) enum Lost {
    /// ほかのラインの控えが、無い・開けない
    Backup(String),
    Failed(String),
}

impl From<String> for Lost {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl Lost {
    pub fn answer(self) -> Out {
        match self {
            Self::Backup(why) => Ok(refuse(404, "no_backup", &why)),
            Self::Failed(why) => Err(why),
        }
    }
}

/// 送られてきた字。空とみなすものは空
pub(super) fn sent(body: &Map<String, J>, name: &str) -> String {
    body.get(name).filter(|v| truthy(v)).map_or_else(String::new, |v| strip(&py_str(v)).to_string())
}
fn asked_date(body: &Map<String, J>, name: &str) -> Option<NaiveDate> {
    body.get(name).and_then(|v| iso_date(&py_str(v)))
}
fn in_order(start: NaiveDate, end: NaiveDate) -> Result<(NaiveDate, NaiveDate), Answer> {
    if start > end { Err(refuse_at(422, "bad_range", BAD_RANGE, "start")) } else { Ok((start, end)) }
}
pub(super) fn bad_date() -> Answer {
    refuse(400, "bad_date", BAD_DATE)
}
/// 画面の期間
pub(super) fn span(body: &Map<String, J>) -> Result<(NaiveDate, NaiveDate), Answer> {
    let (Some(start), Some(end)) = (asked_date(body, "start"), asked_date(body, "end")) else { return Err(bad_date()) };
    in_order(start, end)
}
pub(super) fn checked_span(start: NaiveDate, end: NaiveDate) -> Result<(), Answer> {
    in_order(start, end).map(|_| ())
}
pub(super) fn month_start(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

/// ファイルの名前に使えない字を除く
pub(super) fn safe_name(name: &str, default: &str, most: usize) -> String {
    let kept: String = name.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c)).collect();
    let kept: String = strip(&kept).chars().take(most).collect();
    if kept.is_empty() { default.into() } else { kept }
}

/// 表を CSV に書く。画面に出す文
pub(super) fn write_table(table: &J, path: &Path) -> Done<String> {
    let cells = |v: &J| -> Vec<String> { v.as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or("").to_string()).collect() };
    let mut all = vec![cells(&table["columns"])];
    all.extend(table["rows"].as_array().into_iter().flatten().map(cells));
    pyos::make_dirs(path.parent().unwrap_or(path))?;
    std::fs::write(path, format!("\u{feff}{}", csv_text(&all))).map_err(|e| pyos::open_text(&e, path))?;
    Ok(format!("{} {}行\n{}", text(table, "title"), all.len() - 1, path.display()))
}

fn push_presets(today: NaiveDate) -> J {
    let (first, back) = (month_start(today), |n| today - TimeDelta::days(n));
    let last = first - TimeDelta::days(1);
    let one = |key: &str, label: &str, start: NaiveDate, end: NaiveDate| json!({"key": key, "label": label, "start": start.to_string(), "end": end.to_string()});
    json!([one("this_month", "今月", first, today), one("last_month", "先月", month_start(last), last), one("last_7", "直近7日", back(6), today), one("last_30", "直近30日", back(29), today)])
}

impl Nippou {
    // ---------------------------------------------------------------- どの画面にも共通
    /// 上の帯
    pub(super) fn ribbon(&self, req: &Req) -> Done<J> {
        let given = json!({"ctx": held(&self.work).json(&self.conf, &self.rights)});
        Ok(Screen::new(req.store()?, &given, req.now)?.run("ribbon")?["go"].take())
    }
    /// 時計の直の、作業日
    pub(super) fn business_day(&self, req: &Req) -> Done<NaiveDate> {
        let work = held(&self.work);
        Ok(work.clock(&req.store()?.shift_rows()?).today(req.now, work.day_shift()))
    }
    pub(super) fn own_line(&self) -> String {
        held(&self.work).line.clone()
    }
    pub(super) fn editor(&self) -> bool {
        held(&self.work).editor(&self.rights)
    }
    /// 見てよいライン
    pub(super) fn line_asked(&self, body: &Map<String, J>) -> String {
        line_view::resolve(&sent(body, "line"), &self.own_line(), &self.rights)
    }
    pub(super) fn line_pick(&self) -> J {
        line_view::choices(&self.own_line(), &self.conf, &self.rights)
    }
    pub(super) fn reads_local(&self, line: &str) -> bool {
        line_view::reads_local(line, &self.own_line(), &self.conf, &self.rights)
    }
    /// 読む所
    pub(super) fn place(&self, line: &str, local: bool) -> J {
        if local {
            return json!({"line": line, "places": self.desk.places(), "copied": false});
        }
        let path = line_view::path_for(&self.conf, line).display().to_string();
        json!({"line": line, "places": [&path], "copied": true, "shown": path})
    }
    /// 控えを開けなかったときの断り
    pub(super) fn backup_lost(&self, line: &str, why: Option<&str>) -> Lost {
        let (name, path) = (label(line, ""), line_view::path_for(&self.conf, line).display().to_string());
        Lost::Backup(match why {
            None => format!("{name} の控えがありません: {path}"),
            Some(why) => {
                log::error(VIEW, &format!("{line} の控えを開けませんでした: {path}\n{why}"));
                format!("{name} の控えを開けませんでした: {path}({why})")
            }
        })
    }
    /// 集計を読む仕事を1つ。足りない集計があれば、作る決まりを渡してもう一度
    pub(super) fn seen(&self, what: fn(&J, NaiveDateTime) -> Done<J>, given: &mut J, now: NaiveDateTime) -> Result<J, Lost> {
        let (line, copied) = (text(given, "line").to_string(), given["copied"] == true);
        let failed = |why: String| if copied { self.backup_lost(&line, Some(&why)) } else { Lost::Failed(why) };
        let mut got = what(given, now).map_err(failed)?;
        if got["lacking"] == true {
            given["fill"] = self.desk.fill_rules();
            got = what(given, now).map_err(failed)?;
        }
        if got["missing"] == true { Err(self.backup_lost(&line, None)) } else { Ok(got["view"].take()) }
    }
    /// 集計CSV の置き場所
    pub(super) fn out_dir(&self) -> J {
        let (path, set) = (self.conf.report_dir(), self.stored("report_output_dir"));
        let second = self.conf.report_dir2().filter(|d| *d != path).map_or_else(String::new, |d| d.display().to_string());
        json!({"path": path.display().to_string(), "value": set, "is_default": set.is_empty(), "exists": path.is_dir(), "second": second, "settings_url": "/settings?tab=paths"})
    }
    fn stored(&self, key: &str) -> String {
        self.conf.user.load_all().get(key).and_then(J::as_str).map_or_else(String::new, |t| strip(t).into())
    }

    // ---------------------------------------------------------------- 集計管理
    fn agg_view(&self, line: &str, local: bool, (start, end): (NaiveDate, NaiveDate), now: NaiveDateTime) -> Result<J, Lost> {
        if local {
            // 期間のぶんが先(手元DB に並ぶ順が Python と同じになる)
            self.desk.fill_missing(start, end, Some(line))?;
            self.desk.fill_missing(start - LOOK_BACK, end, Some(line))?;
        }
        let mut given = self.place(line, local);
        (given["start"], given["end"]) = (start.to_string().into(), end.to_string().into());
        self.seen(view::agg, &mut given, now)
    }

    fn agg_page(&self, req: &Req) -> Out {
        let (line, end) = (self.own_line(), self.business_day(req)?);
        let days = (month_start(end), end);
        let first = match self.agg_view(&line, self.reads_local(&line), days, req.now) {
            Err(Lost::Backup(_)) => self.agg_view(&line, true, days, req.now),
            other => other,
        };
        let first = match first {
            Ok(v) => v,
            Err(lost) => return lost.answer(),
        };
        self.page(req, "agg.html", "agg", self.ribbon(req)?, json!({
            "agg": first, "line_pick": self.line_pick(), "push_presets": push_presets(end), "out_dir": self.out_dir(), "code99_shown": self.editor(), "code99_title": "内訳番号99 の時間"}))
    }

    fn agg_tables(&self, req: &Req) -> Out {
        let body = req.body();
        let days = match span(&body) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let line = self.line_asked(&body);
        button("agg_tables", &line, &format!("{}~{}", days.0, days.1));
        self.agg_view(&line, self.reads_local(&line), days, req.now).map_or_else(Lost::answer, |v| Ok(say(200, &v)))
    }

    fn agg_csv(&self, req: &Req) -> Out {
        let body = req.body();
        let days = match span(&body) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let line = self.line_asked(&body);
        match self.agg_view(&line, self.reads_local(&line), days, req.now) {
            Err(lost) => lost.answer(),
            Ok(v) => Ok(self.write_tables(&v, "agg_csv", "集計CSVの書き出しに失敗しました", [&days.0.to_string(), &days.1.to_string(), &line])),
        }
    }

    fn agg_path(&self, key: &str, [start, end, line]: [&str; 3]) -> PathBuf {
        let name = match key {
            "days" => "日別",
            "shifts" => "直別",
            "by_key" => "ロット別",
            "lots" => "ロット一覧",
            "push_log" => "共有保存の履歴",
            "code99_lines" => "内訳番号99_ライン別",
            "code99_shifts" => "内訳番号99_直別",
            "code99_workers" => "内訳番号99_作業者別",
            "code99_months" => "内訳番号99_月ごと",
            other => other,
        };
        self.conf.report_dir().join(format!("集計_{name}_{start}_{end}_{}.csv", safe_name(line, "Unknown", 80)))
    }

    /// 画面の表ぜんぶを CSV に
    fn write_tables(&self, v: &J, name: &str, failed: &str, of: [&str; 3]) -> Answer {
        let all: Done<Vec<String>> = v["tables"].as_array().into_iter().flatten().map(|t| write_table(t, &self.agg_path(text(t, "key"), of))).collect();
        match all {
            Err(why) => cannot_write(AGG, failed, &why),
            Ok(files) => {
                button(name, of[2], &format!("{}~{}", of[0], of[1]));
                say(200, &json!({"message": files.join("\n"), "files": files}))
            }
        }
    }

    // ---------------------------------------------------------------- 共有保存の履歴
    fn pushes(&self, req: &Req) -> Done<Result<(String, J), Answer>> {
        let body = req.body();
        let (start, end) = match span(&body) {
            Ok(days) => days,
            Err(no) => return Ok(Err(no)),
        };
        let line = self.scope(&body);
        let shown = self.conf.access_db().display().to_string();
        let shared = json!({"places": [&shown], "shown": shown, "header": "T_日報ヘッダー_{line}", "detail": "T_日報明細_{line}", "seconds": SHARED.0, "cap": SHARED.1});
        let mut got = push_log::view(&json!({"places": self.desk.places(), "shared": shared, "line": line, "start": start.to_string(), "end": end.to_string()}))?;
        Ok(Ok((line, got["view"].take())))
    }
    /// 全ラインなら空
    fn scope(&self, body: &Map<String, J>) -> String {
        if body.get("scope").is_some_and(|s| s == "all") { String::new() } else { self.own_line() }
    }

    fn push_log_csv(&self, req: &Req) -> Out {
        let (line, v) = match self.pushes(req)? {
            Ok(found) => found,
            Err(no) => return Ok(no),
        };
        let line = or_every(&line);
        let (start, end) = (text(&v, "start"), text(&v, "end"));
        let path = self.agg_path("push_log", [start, end, line]);
        Ok(match write_table(&v["table"], &path) {
            Err(why) => cannot_write(AGG, "共有保存の履歴のCSVを書けませんでした", &why),
            Ok(message) => {
                button("push_log_csv", line, &format!("{start}~{end}"));
                say(200, &json!({"file": path.display().to_string(), "message": message}))
            }
        })
    }

    // ---------------------------------------------------------------- 内訳番号99
    fn code99(&self, req: &Req) -> Done<Result<J, Answer>> {
        if !self.editor() {
            return Ok(Err(refuse(403, "not_admin", NOT_ADMIN)));
        }
        let (body, today) = (req.body(), self.business_day(req)?);
        let given = |name: &str| body.get(name).filter(|v| truthy(v)).map(py_str);
        let end = given("end").map_or(Some(today), |t| iso_date(&t));
        let start = given("start").map(|t| strip(&t).to_string()).filter(|t| !t.is_empty()).map(|t| iso_date(&t));
        let (Some(end), None | Some(Some(_))) = (end, start) else { return Ok(Err(bad_date())) };
        let start = start.flatten();
        if let Some(Err(no)) = start.map(|s| checked_span(s, end)) {
            return Ok(Err(no));
        }
        let (line, pick) = (self.line_asked(&body), self.line_pick());
        let mut lines: Vec<String> = if pick["shown"] == true { pick["lines"].as_array().into_iter().flatten().map(|l| text(l, "code").to_string()).collect() } else { vec![self.own_line()] };
        if !lines.contains(&line) {
            lines.push(line.clone());
        }
        let places: Vec<J> = lines.iter().map(|l| self.place(l, self.reads_local(l))).collect();
        let mut got = view::code99(&json!({"lines": places, "line": line, "start": start.map_or_else(String::new, |s| s.to_string()), "end": end.to_string(), "today": today.to_string()}), req.now)?;
        Ok(Ok(got["view"].take()))
    }

    fn code99_csv(&self, req: &Req) -> Out {
        Ok(self.code99(req)?.map_or_else(|no| no, |v| self.write_tables(&v, "agg_code99_csv", "内訳番号99 の時間のCSVを書けませんでした", ["start", "end", "line"].map(|n| text(&v, n)))))
    }

    // ---------------------------------------------------------------- 標準作業時間
    fn standard_page(&self, req: &Req) -> Out {
        let (today, set, base) = (self.business_day(req)?, self.stored("standard_time_output_dir"), self.out_dir());
        let out_dir = json!({"key": "standard_time_output_dir", "label": "標準作業時間CSVの出力パス", "path": self.conf.standard_out_dir().display().to_string(), "value": set, "same_as_report": set.is_empty(), "report_path": base["path"],
            "is_default": set.is_empty() && base["is_default"] == true, "settings_url": "/settings?tab=paths"});
        self.page(req, "standard_time.html", "standard", self.ribbon(req)?, json!({
            "line": self.own_line(), "tabs": TABS.map(|(key, label, note)| json!({"key": key, "label": label, "note": note})), "default_tab": TABS[0].0, "overrun_rule": overrun_rule(), "db_path": self.conf.standard_db().display().to_string(),
            "month_start": month_start(today).to_string(), "today": today.to_string(), "out_dir": out_dir, "power_groups": POWER_GROUPS, "power_lead": POWER_LEAD, "power_definition": POWER_DEFINITION, "guide": standard_guide::view()?["view"]}))
    }

    /// 標準・同条件の作業・梱包力。`csv` なら、表をファイルへ
    fn timed(&self, req: &Req, what: &str, csv: bool) -> Out {
        let body = req.body();
        let group = body.get("group").map_or_else(String::new, |g| if what == "power" { strip(&py_str(g)).into() } else { g.as_str().unwrap_or("").into() });
        let line = if what == "works" { self.own_line() } else { self.scope(&body) };
        let (staff, problem) = if what == "works" || ["worker", "operator"].contains(&group.as_str()) { self.desk.masters.staff(&self.conf, &self.copier) } else { Default::default() };
        let (shown, run) = (self.conf.standard_db().display().to_string(), match what {
            "standard" => standard_view::standard,
            "works" => standard_view::works,
            _ => standard_view::power,
        });
        let members: Vec<J> = staff.iter().map(|m| json!([m.name, m.team, m.operator])).collect();
        let got = run(&json!({"places": [&shown], "shown": shown, "payload": body, "line": line, "staff": members}))?;
        let no = &got["refused"];
        if !no.is_null() {
            return Ok(refuse_at(no["status"].as_u64().unwrap_or(400) as u16, "bad_condition", text(no, "message"), text(no, "field")));
        }
        if !problem.is_empty() {
            log::error(STAFF, &format!("班員名簿を読めませんでした(班は「不明」、オペレーターは「区分なし」で数えます)\n{problem}"));
        }
        let v = &got["view"];
        if !csv {
            return Ok(say(200, v));
        }
        let (today, table, mut line) = (req.now.date(), &v["table"], or_every(&line));
        let mut note = text(table, "note");
        let (name, failed, file) = match what {
            "standard" => {
                let head = match group.as_str() { "worker" => "_作業者ごと", "operator" => "_オペレーター構成ごと", _ => "" };
                ("standard_time_csv", "標準作業時間のCSVを書けませんでした", format!("標準作業時間{head}_{today}_{}.csv", safe_name(line, "Unknown", 80)))
            }
            "works" => {
                let c = &v["condition"];
                line = or_every(text(c, "line"));
                note = note.strip_suffix("・大きく超過だけ").unwrap_or(note);
                let parts: Vec<String> = ["purpose_code", "packing_spec_no", "size"].map(|n| text(c, n).replace(',', "・")).into_iter().filter(|t| !t.is_empty()).collect();
                let cond = parts.join(if c["join"] == "or" { "_又は_" } else { "_" });
                ("standard_time_works_csv", "同条件の作業のCSVを書けませんでした", format!("同条件作業_{today}_{}_{}.csv", safe_name(line, "-", 80), safe_name(&cond, "-", 80)))
            }
            _ => ("standard_time_power_csv", "梱包力のCSVを書けませんでした", format!("梱包力_{}ごと_{today}_{}.csv", safe_name(text(v, "group_label"), "-", 80), safe_name(line, "-", 80))),
        };
        let path = self.conf.standard_out_dir().join(file);
        Ok(match write_table(table, &path) {
            Err(why) => cannot_write(STANDARD, failed, &why),
            Ok(message) => {
                button(name, line, note);
                say(200, &json!({"file": path.display().to_string(), "message": message}))
            }
        })
    }

    fn standard_backfill(&self, req: &Req) -> Out {
        let (start, end) = match span(&req.body()) {
            Ok(days) => days,
            Err(no) => return Ok(no),
        };
        let line = self.own_line();
        button("standard_time_backfill", &line, &format!("{start}~{end}"));
        let _busy = self.desk.running.begin("標準作業時間の取り込み");
        Ok(match self.desk.standard_backfill(start, end, &line) {
            Err(why) => {
                log::error(STANDARD, &format!("標準作業時間の取り込みに失敗しました\n{why}"));
                refuse(500, "backfill_failed", &format!("取り込みに失敗しました: {why}"))
            }
            Ok(mut got) => {
                if text(&got, "error").is_empty() && got["shifts"] == 0 {
                    got["message"] = "この期間に集計のある直はありませんでした".into();
                }
                say(200, &got)
            }
        })
    }
}

fn or_every(line: &str) -> &str {
    if line.is_empty() { EVERY_LINE } else { line }
}
pub(super) fn cannot_write(from: &str, what: &str, why: &str) -> Answer {
    log::error(from, &format!("{what}\n{why}"));
    refuse(500, "write_failed", &format!("出力に失敗しました: {why}"))
}
