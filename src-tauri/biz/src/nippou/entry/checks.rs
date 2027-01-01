//! 保存の前の検査(元: `logic/save_checks.py` `services/shift_check.py`)

use std::collections::BTreeSet;

use chrono::NaiveDate;
use serde_json::{json, Value as J};

use super::clock::{Clock, OVERTIME_ENDS};
use super::dec::Dec;
use super::times::{elapsed, hhmm, normal, shift_limit, shift_minutes, stop_minutes, MARKS};
use super::{get, number, trim, Fields, DAY, STOPS};
use crate::line_names;
use crate::nippou::rest::{self, Line};
use crate::nippou::shift::{chosen, ShiftRow};
use crate::nippou::store::{Done, Store};
use crate::pynum::{format_g, strip};
use crate::pystr::nfkc;

pub const PASS: &str = "設備移動のため保存";
const UNSAVED: &str = "── 画面のページは、まだ保存していない中身(打ったとおり)で確かめました。「保存(確定)」を押すまで、共有へは出ません";
const NEEDED_BREAK: i64 = 60;

/// 明細の1行
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub page: i64,
    pub row_no: i64,
    pub cells: Fields,
}

impl Row {
    pub fn get(&self, name: &str) -> &str {
        get(&self.cells, name)
    }
    pub fn trim(&self, name: &str) -> &str {
        trim(&self.cells, name)
    }
    fn at(&self) -> (i64, i64) {
        (self.page, self.row_no)
    }
    fn times(&self) -> [&str; 4] {
        ["KZ", "KH", "SZ", "SH"].map(|n| self.trim(n))
    }
    /// 中身があるか
    pub fn filled(&self) -> bool {
        self.cells.values().any(|v| !strip(v).is_empty())
    }
    /// 前のページから写った開始だけか
    fn carried(&self) -> bool {
        self.row_no == 1 && self.cells.iter().all(|(k, v)| k == "KZ" || k == "KH" || strip(v).is_empty())
    }
}

/// 1行も打っていないか
pub fn empty(rows: &[Row]) -> bool {
    rows.iter().all(|r| !r.filled() || r.carried())
}

/// 見つけた、直すところ
#[derive(Clone, Debug, Default)]
pub struct Finding {
    pub code: &'static str,
    pub message: String,
    pub how: String,
    pub page: i64,
    pub row: i64,
    pub field: String,
    pub sound: &'static str,
    pub skippable: bool,
}

impl Finding {
    fn of(code: &'static str, row: &Row, field: &str, message: String, how: impl Into<String>) -> Self {
        Self { code, message, how: how.into(), page: row.page, row: row.row_no, field: field.into(), ..Self::default() }
    }
    fn sound(self, sound: &'static str) -> Self {
        Self { sound, ..self }
    }
    pub fn at_shift_end(&self) -> bool {
        ["shift_end", "short_break"].contains(&self.code)
    }
    pub fn place(&self) -> String {
        [(self.page, "ページ"), (self.row, "行目")].iter().filter(|(n, _)| *n != 0).map(|(n, unit)| format!("{n}{unit}")).collect::<Vec<_>>().join(" ")
    }
    pub fn json(&self) -> J {
        json!({"code": self.code, "message": self.message, "how": self.how, "page": self.page, "row": self.row, "field": self.field, "sound": self.sound, "skippable": self.skippable, "where": self.place(), "at_shift_end": self.at_shift_end()})
    }
}

/// 記号をくらべる形に
pub fn code_key(text: &str) -> String {
    strip(&nfkc(text).replace([' ', '\u{3000}'], "")).into()
}

fn whole(text: &str) -> i64 {
    number(text).unwrap_or(0.0) as i64
}

/// 直の条件
#[derive(Default)]
pub struct Rules {
    pub shift: String,
    pub start: String,
    pub end: String,
    /// 4直・5直の、残業を含めた終わり
    pub overtime: String,
    /// 1行の作業時間の上限。0 なら見ない
    pub limit: i64,
    pub codes: BTreeSet<String>,
    /// 昼の稼働が「有」
    pub day_work: bool,
}

impl Rules {
    fn day_shift(&self) -> bool {
        self.shift.contains("日勤") || self.shift.contains('昼')
    }
    pub(super) fn latest_end(&self) -> String {
        let (end, over) = (normal(&self.end), normal(&self.overtime));
        if end.is_empty() {
            return end;
        }
        if !over.is_empty() {
            return over;
        }
        if self.day_shift() { OVERTIME_ENDS.iter().map(|t| normal(t)).fold(end, |a, b| a.max(b)) } else { end }
    }
}

fn packs(rows: &[&Row], out: &mut Vec<Finding>) {
    struct Lot<'a> {
        no: &'a str,
        packed: Option<f64>,
        limit: f64,
        rows: Vec<&'a Row>,
    }
    let mut lots: Vec<Lot> = Vec::new();
    let mut current = None;
    for row in rows {
        let no = row.trim("LOT");
        if !no.is_empty() {
            current = Some(lots.iter().position(|l| l.no == no).unwrap_or_else(|| {
                lots.push(Lot { no, packed: None, limit: number(row.get("KEN")).unwrap_or(0.0), rows: Vec::new() });
                lots.len() - 1
            }));
        }
        if let Some(lot) = current.map(|i| &mut lots[i]) {
            lot.packed = Some(lot.packed.unwrap_or(0.0) + (whole(row.get("MAI")) * whole(row.get("TUT"))) as f64);
            lot.rows.push(row);
        }
    }
    for lot in &lots {
        let total = lot.packed.unwrap_or(0.0);
        if total <= lot.limit {
            continue;
        }
        out.extend(lot.rows.iter().filter(|r| !r.trim("KEN").is_empty()).map(|r| {
            Finding::of("pack_over", r, "KEN", format!("ロット {}: 梱包数 {} が検入枚数 {} を超えています", lot.no, format_g(total, 6), format_g(lot.limit, 6)),
                "個装単位の枚数と梱包単位の包数、検入枚数のどれかが違います。紙と見比べて直してください").sound("pack_over")
        }));
    }
}

fn stops(rows: &[&Row], codes: &BTreeSet<String>, out: &mut Vec<Finding>) {
    let known: BTreeSet<String> = codes.iter().filter(|c| !strip(c).is_empty()).map(|c| code_key(c)).collect();
    if !known.is_empty() {
        for row in rows {
            for (n, (code, _)) in STOPS.iter().enumerate() {
                let text = row.trim(code);
                if !text.is_empty() && !known.contains(&code_key(text)) {
                    out.push(Finding::of("unknown_stop", row, code, format!("停止内訳にない記号です: 作業停止{} 「{text}」", n + 1), "停止の記号は一覧から選んでください。一覧に無いものは集計のどこにも入りません").sound("unknown_stop"));
                }
            }
        }
    }
    for row in rows {
        for ((code_field, time_field), mark) in STOPS.iter().zip(MARKS) {
            let (code, raw, n) = (row.trim(code_field), row.trim(time_field), row.row_no);
            let timed = stop_minutes(raw).positive();
            if !code.is_empty() && !timed {
                out.push(Finding::of("stop_no_time", row, time_field, format!("{n}行目：作業停止{mark}「{code}」の時間が入っていません"), format!("作業停止{mark}の時間(分)を打ってください。停止でなければ記号を消してください")).sound("unknown_stop"));
            } else if code.is_empty() && timed {
                out.push(Finding::of("stop_no_code", row, code_field, format!("{n}行目：作業停止{mark}の時間({raw}分)に記号がありません"), format!("作業停止{mark}の記号を一覧から選んでください。停止でなければ時間を消してください")).sound("unknown_stop"));
            }
        }
    }
}

fn row_times(rows: &[&Row], limit: i64, out: &mut Vec<Finding>) {
    let last = last_page(rows);
    // ページの最後の行は、次のページへ続くことがある
    let bridges: BTreeSet<(i64, i64)> = rows.iter().filter(|r| r.page < last && !r.trim("SH").is_empty()).fold(std::collections::BTreeMap::new(), |mut m, r| {
        m.insert(r.page, r.row_no);
        m
    }).into_iter().collect();
    for row in rows {
        let Some(minutes) = span(row) else { continue };
        let n = row.row_no;
        if minutes == 0 {
            out.push(Finding::of("same_time", row, "SZ", format!("{n}行目の時間入力が正しくありません。開始時間と終了時間が同じになっています"), "どちらかの打ち間違いです。紙と見比べて直してください"));
        } else if limit != 0 && minutes > limit && !bridges.contains(&row.at()) {
            out.push(Finding::of("over_shift_row", row, "KZ", format!("{n}行目の作業時間 {minutes}分 が、直の規定時間 {limit}分 を超えています"), "開始時間か終了時間の打ち間違いです。日をまたぐ3直は、終了が翌朝でも構いません"));
        }
    }
}

fn last_page(rows: &[&Row]) -> i64 {
    rows.iter().filter(|r| !r.trim("SH").is_empty()).map(|r| r.page).max().unwrap_or(0)
}

fn span(row: &Row) -> Option<i64> {
    let parts = row.times();
    parts.iter().all(|p| number(p).is_some()).then(|| elapsed(parts))
}

fn negative(rows: &[&Row]) -> Vec<Finding> {
    rows.iter().filter(|r| STOPS.iter().any(|(_, m)| !r.trim(m).is_empty())).filter_map(|row| {
        let total: Dec = STOPS.iter().map(|(_, m)| stop_minutes(row.trim(m))).collect::<Vec<_>>().iter().sum();
        if !(&Dec::from(span(row).unwrap_or(0)) - &total).negative() {
            return None;
        }
        let rest = STOPS.iter().any(|(code, _)| rest::is_rest(row.get(code)));
        Some(Finding::of("negative_time", row, "TH", format!("{}行目：作業時間がマイナスです", row.row_no),
            format!("停止時間が作業時間を超えていないか確かめてください{}", if rest { "(休憩とほかの停止が重なっていないかも)" } else { "" })).sound("negative_time"))
    }).collect()
}

/// 休憩を確かめる形へ
pub fn rest_line(row: &Row) -> Line {
    Line {
        page: row.page, row_no: row.row_no, times: ["KZ", "KH", "SZ", "SH"].map(|n| row.get(n).into()),
        stops: STOPS.iter().map(|(c, m)| (row.get(c).into(), row.get(m).into())).collect(), range: row.get("break_range").into(),
    }
}

fn break_times(rows: &[&Row], rules: &Rules, negative: &[Finding], out: &mut Vec<Finding>) {
    if rows.iter().all(|r| r.trim("break_range").is_empty()) {
        return;
    }
    let lines: Vec<Line> = rows.iter().map(|r| rest_line(r)).collect();
    let found = rest::shift_issues(&lines, rest::shift_window(&rules.start, &rules.latest_end()), &rules.shift);
    for (row, issues) in rows.iter().zip(found) {
        let minus = negative.iter().any(|f| (f.page, f.row) == row.at());
        out.extend(issues.into_iter().filter(|m| !(minus && rest::is_other_stops(m))).map(|m| {
            Finding::of("break_time", row, "break_range", format!("休憩の時刻: {m}"), "表の下の「休憩の時刻」の欄で直してください(何時から何時まで休んだか。分は作業停止の休憩の欄)")
        }));
    }
}

fn shift_end(rows: &[&Row], rules: &Rules, out: &mut Vec<Finding>) {
    if rules.end.is_empty() {
        return;
    }
    let page = last_page(rows);
    let Some(last) = rows.iter().rev().find(|r| r.page == page && !r.trim("SH").is_empty()) else { return };
    let mut wanted = vec![rules.end.as_str()];
    if rules.day_shift() {
        wanted.extend(OVERTIME_ENDS);
    }
    let text = |h: &str, m: &str| format!("{:02}:{:02}", whole(h), whole(m));
    let actual = text(last.get("SZ"), last.get("SH"));
    if wanted.iter().any(|t| t.split_once(':').is_some_and(|(h, rest)| text(h, rest.split(':').next().unwrap_or("")) == actual)) {
        return;
    }
    let over = normal(&rules.overtime);
    if !over.is_empty() {
        if let (Some(a), Some(s), Some(u)) = (hhmm(&actual), hhmm(&rules.end), hhmm(&over)) {
            if (a - s).rem_euclid(DAY) <= (u - s).rem_euclid(DAY) {
                return;
            }
        }
    }
    let allowed = if over.is_empty() { wanted.join(" / ") } else { format!("{}〜{over}(残業)", rules.end) };
    out.push(Finding { skippable: true, ..Finding::of("shift_end", last, "SZ", format!("最終時間まで入力がないのでは？ 最後の行の終了は {actual}、{}の定時は {allowed} です", rules.shift),
        "直の終わりまで行を埋めてください。設備移動などで途中までのときは、そのまま保存もできます") });
}

fn all_stop(rows: &[&Row]) -> bool {
    rows.iter().all(|r| r.trim("LOT").is_empty()) && rows.iter().any(|r| r.times().iter().all(|t| !t.is_empty()) && !r.trim("S").is_empty())
}

fn short_break(rows: &[&Row], day_work: bool, out: &mut Vec<Finding>) {
    if day_work || all_stop(rows) {
        return;
    }
    let total: Dec = rows.iter().flat_map(|r| STOPS.iter().filter(|(c, _)| rest::is_rest(r.get(c))).map(|(_, m)| stop_minutes(r.get(m)))).collect::<Vec<_>>().iter().sum();
    let total = Dec::of(total.float()).unwrap_or(total);          // Python は、合計を float にしてから字にする
    if total < Dec::from(NEEDED_BREAK) {
        out.push(Finding { code: "short_break", message: format!("{}分しか休憩の入力がありません。{NEEDED_BREAK}分必要です", total.plain().fixed()), field: "S".into(), skippable: true,
            how: "休憩は停止の記号「0」で入れます。設備移動などで本当に取れていないときは、そのまま保存もできます".into(), ..Finding::default() });
    }
}

fn total_work(rows: &[&Row], rules: &Rules, out: &mut Vec<Finding>) {
    let available = shift_minutes(&rules.start, &rules.latest_end());
    let worked: Vec<(Dec, i64, i64)> = rows.iter().map(|r| (stop_minutes(r.get("TIM")), r.page, r.row_no)).collect();
    let total: Dec = worked.iter().map(|w| &w.0).sum();
    if available <= 0 || total <= Dec::from(available) {
        return;
    }
    let text = |d: &Dec| d.plain().fixed();
    let mut long: Vec<&(Dec, i64, i64)> = worked.iter().filter(|w| w.0.positive()).collect();
    let mut pages: std::collections::BTreeMap<i64, Dec> = Default::default();
    for (minutes, page, _) in &long {
        let sum = pages.entry(*page).or_insert(Dec::from(0));
        *sum = &*sum + minutes;
    }
    long.sort_by(|a, b| b.cmp(a));
    let list = |items: Vec<String>| items.join("、");
    let how = format!("ページごとの合計は {} です{}。長いほうから {}。開始・終了が違っていないか、別の直の行が紛れていないかを見てください",
        list(pages.iter().map(|(p, m)| format!("{p}ページ {}分", text(m))).collect()),
        if pages.len() > 1 { "。いま開いているページだけでは合いません ── ほかのページも見てください" } else { "" },
        list(long.iter().take(3).map(|(m, p, r)| format!("{p}ページ {r}行目 {}分", text(m))).collect()));
    out.push(Finding { code: "over_shift_total", field: "TIM".into(), how,
        message: format!("{}の作業可能時間（{available}分）を超えています。合計 {}分 / 超過 {}分", rules.shift, text(&total), text(&(&total - &Dec::from(available)))), ..Finding::default() });
}

/// 直ぜんぶを確かめる
pub fn run_all(rows: &[Row], rules: &Rules) -> Vec<Finding> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<&Row> = rows.iter().collect();
    rows.sort_by_key(|r| r.at());
    let mut out = Vec::new();
    packs(&rows, &mut out);
    stops(&rows, &rules.codes, &mut out);
    row_times(&rows, rules.limit, &mut out);
    let minus = negative(&rows);
    out.extend(minus.iter().cloned());
    break_times(&rows, rules, &minus, &mut out);
    shift_end(&rows, rules, &mut out);
    short_break(&rows, rules.day_work, &mut out);
    total_work(&rows, rules, &mut out);
    out
}

/// 確かめた結果
pub struct Report {
    pub key: (String, String, String),
    pub pages: usize,
    pub rows: usize,
    pub findings: Vec<Finding>,
    pub skipped: Vec<Finding>,
    pub unsaved: bool,
}

impl Report {
    pub fn key_text(&self) -> String {
        format!("{} {} {}", self.key.0, line_names::label(&self.key.1, ""), self.key.2)
    }
    pub fn message(&self) -> String {
        let key = self.key_text();
        let head = if !self.findings.is_empty() {
            let kinds: BTreeSet<&str> = self.findings.iter().map(|f| f.code).collect();
            format!("{key}: 直すところが {}件（{}種類）あります", self.findings.len(), kinds.len())
        } else if self.skipped.is_empty() {
            format!("{key}: 直すところはありません")
        } else {
            format!("{key}: {}件を「{PASS}」で通しました", self.skipped.len())
        };
        if self.unsaved { format!("{head}\n{UNSAVED}") } else { head }
    }
    pub fn json(&self) -> J {
        let list = |all: &[Finding]| all.iter().map(Finding::json).collect::<Vec<_>>();
        json!({"report_date": self.key.0, "line": self.key.1, "shift": self.key.2, "pages": self.pages, "rows": self.rows, "ok": self.findings.is_empty(), "message": self.message(),
            "sound": self.findings.iter().map(|f| f.sound).find(|s| !s.is_empty()), "unsaved": self.unsaved, "findings": list(&self.findings), "skipped": list(&self.skipped)})
    }
}

/// 明細の欄ぜんぶ
pub const CELLS: [&str; 39] = [
    "LOT", "ZAI", "SIZ", "KEN", "KZ", "KH", "SZ", "SH", "HIT", "AI", "MAI", "TUT", "VC", "ET", "S", "TH", "SS", "THS", "STH", "THT", "S4", "TH4", "S5", "TH5", "CON", "WEI", "TIM", "UNI",
    "others1", "others2", "others3", "others4", "others5", "others6", "keisu", "reason", "hiki_no", "box_course", "break_range",
];

/// 手元の1ページ: 見出しの7つと、明細
#[derive(Clone, Default)]
pub struct Page {
    pub page: i64,
    pub head: Vec<String>,
    pub rows: Vec<Row>,
}

const PRINTED: [&str; 35] = [
    "LOT", "ZAI", "SIZ", "KEN", "KZ", "KH", "SZ", "SH", "HIT", "AI", "MAI", "TUT", "VC", "ET", "S", "TH", "SS", "THS", "STH", "THT", "CON", "WEI", "TIM", "UNI", "others1", "others2", "others3", "others4", "others5", "others6", "keisu", "S4", "TH4", "S5", "TH5",
];

impl Page {
    fn day_work(&self) -> bool {
        self.head.get(1).is_some_and(|v| v == "有")
    }
    /// くらべる形(元: `logic/fingerprint.page_fingerprint`)
    fn print(&self) -> Vec<Vec<String>> {
        let mut rows: Vec<&Row> = self.rows.iter().collect();
        rows.sort_by_key(|r| r.row_no);
        let mut out = vec![self.head.iter().map(|v| strip(v).to_string()).collect()];
        out.extend(rows.iter().filter(|r| PRINTED.iter().any(|n| !r.trim(n).is_empty())).map(|r| {
            std::iter::once(r.row_no.to_string()).chain(PRINTED.iter().map(|n| r.trim(n).to_string())).collect()
        }));
        out
    }
}

/// 確かめる直と、画面のこと
pub struct Ask<'a> {
    pub key: (String, String, String),
    pub codes: BTreeSet<String>,
    pub admin: bool,
    /// 途中までの保存を通す
    pub skip: bool,
    pub screen: Option<&'a Page>,
}

/// その直の条件(元: `check_bounds`)
pub(super) fn rules(shifts: &[ShiftRow], ask: &Ask, day_work: bool) -> Rules {
    let (line, shift) = (&ask.key.1, &ask.key.2);
    let clock = Clock::for_line(shifts, line);
    let (mut start, end) = clock.bounds_text(shift);
    let mut overtime = String::new();
    if clock.extra(shift).is_some() {
        let day = NaiveDate::from_ymd_opt(2001, 1, 1).unwrap_or_default();
        let text = |t: chrono::NaiveDateTime| t.format("%H:%M").to_string();
        start = clock.window_start(shift, day).map_or(start, text);
        overtime = clock.input_close_at(shift, day).map(text).unwrap_or_default();
    }
    let times: Vec<(String, String, String)> = chosen(shifts, line).into_iter().map(|(k, r)| (k.into(), r.start.clone(), r.end.clone())).collect();
    Rules { limit: shift_limit(&times, shift, ask.admin), shift: shift.clone(), start, end, overtime, codes: ask.codes.clone(), day_work }
}

/// 送る前の検査(元: `shift_check.run`)
pub fn run(store: &Store, ask: &Ask) -> Done<Report> {
    let screen = ask.screen.filter(|s| !empty(&s.rows));
    let saved = store.entry_pages(&ask.key)?;
    let mut report = Report { key: ask.key.clone(), pages: saved.len(), rows: 0, findings: Vec::new(), skipped: Vec::new(), unsaved: false };
    let others: Vec<&Page> = saved.iter().filter(|p| screen.is_none_or(|s| s.page != p.page)).collect();
    let mut day_work = others.iter().any(|p| p.day_work());
    let mut rows: Vec<Row> = others.iter().flat_map(|p| p.rows.iter().cloned()).collect();
    if let Some(s) = screen {
        rows.extend(s.rows.iter().cloned());
        day_work |= s.day_work();
        report.unsaved = saved.iter().find(|p| p.page == s.page).is_none_or(|p| {
            let mut shown = s.clone();
            for row in &mut shown.rows {
                if let Some(kept) = p.rows.iter().find(|r| r.row_no == row.row_no) {
                    row.cells.insert("keisu".into(), kept.get("keisu").into());
                }
            }
            p.print() != shown.print()
        });
        report.pages = report.pages.max(1);
    }
    if rows.is_empty() {
        return Ok(Report { pages: 0, unsaved: false, ..report });
    }
    let found = run_all(&rows, &rules(&store.shift_rows()?, ask, day_work));
    report.rows = rows.len();
    (report.skipped, report.findings) = found.into_iter().partition(|f| ask.skip && f.skippable);
    Ok(report)
}

/// 保存の前の検査(元: `shift_check.run_for_save`)。直の終わりまでに埋めるものは言わない
pub fn run_for_save(store: &Store, ask: &Ask, page: &Page) -> Done<Report> {
    let saved = store.entry_pages(&ask.key)?;
    let others: Vec<&Page> = saved.iter().filter(|p| p.page != page.page).collect();
    let day_work = page.day_work() || others.iter().any(|p| p.day_work());
    let mut rows: Vec<Row> = others.iter().flat_map(|p| p.rows.iter().cloned()).collect();
    rows.extend(page.rows.iter().cloned());
    let mut report = Report { key: ask.key.clone(), pages: 0, rows: rows.len(), findings: Vec::new(), skipped: Vec::new(), unsaved: false };
    if !rows.is_empty() {
        report.pages = 1;
        report.findings = run_all(&rows, &rules(&store.shift_rows()?, ask, day_work)).into_iter().filter(|f| !f.at_shift_end()).collect();
    }
    Ok(report)
}

impl Row {
    /// 画面から来た1行(`row_no` と、小文字の欄の名前)
    pub fn read(given: &J) -> Self {
        let cells = CELLS.iter().map(|n| (n.to_string(), given[n.to_lowercase()].as_str().unwrap_or("").to_string())).collect();
        Self { page: given["page"].as_i64().unwrap_or(0), row_no: given["row_no"].as_i64().unwrap_or(0), cells }
    }
}

impl Page {
    fn read(given: &J) -> Self {
        let head = crate::nippou::hand::HEAD.iter().map(|n| given["head"][*n].as_str().unwrap_or("").to_string()).collect();
        Self { page: given["page"].as_i64().unwrap_or(0), head, rows: given["rows"].as_array().into_iter().flatten().map(Row::read).collect() }
    }
}

pub fn answer(store: &Store, key: &crate::nippou::store::Key, given: &J) -> Done<J> {
    let page = given["page"].is_object().then(|| Page::read(&given["page"]));
    let codes = given["codes"].as_array().into_iter().flatten().filter_map(J::as_str).map(String::from).collect();
    let ask = Ask { key: key.clone(), codes, admin: given["admin"] == true, skip: given["skip"] == true, screen: page.as_ref() };
    let report = match (&page, given["act"] == "save") {
        (Some(page), true) => run_for_save(store, &ask, page)?,
        _ => run(store, &ask)?,
    };
    Ok(report.json())
}
