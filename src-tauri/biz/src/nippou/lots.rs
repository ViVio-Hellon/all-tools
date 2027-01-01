//! ロットを探す(元: `presenters/lot_search.py`)
//!
//! 手元のページが、共有の同じページより先。共有を読めないときだけ、ほかのラインの控えも見る

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, NaiveDateTime};
use nippou_core::date::Date;
use serde_json::{json, Value as J};

use super::agg::Table;
use super::shared_reports::{Readout, Shared, Status};
use super::standard_view::{answer, in_order, BadRequest, Checked};
use super::store::{shift_key, Done, Head, PageKey, Store};
use super::summary::{day, first_file, to_chrono};
use super::text;
use super::view::any_there;
use crate::line_names::{self, DEFINITIONS};
use crate::log;
use crate::pyjson::text_or_empty;
use crate::pynum::{py_int, strip};
use crate::pystr::nfkc;
use crate::pytime::iso_date;

const NAME: &str = "nippou.presenters.lot_search";
const ALL: &str = "*";
pub(super) const LOT_LENGTH: usize = 7;
const RECALL_LOCAL: &str = "/api/settings/recall";
const RECALL_BACKUP: &str = "/api/records/backup/open";

/// 明細から読む欄(手元の列・共有の列)
pub const DETAIL: [(&str, &str); 12] = [
    ("lot", "LOT"), ("zai", "ZAI"), ("siz", "SIZ"), ("ken", "KEN"), ("kz", "KZ"), ("kh", "KH"), ("sz", "SZ"), ("sh", "SH"), ("con", "CON"), ("wei", "WEI"), ("others2", "Others2"), ("others3", "Others3"),
];
/// (見出し, 数の列か)
const COLUMNS: [(&str, bool); 17] = [
    ("作業日", false), ("ライン", false), ("直", false), ("ページ", true), ("行", true), ("ロット№", false), ("材・調質", false), ("厚×幅×丈", false), ("検入枚数", true), ("開始", false), ("終了", false), ("実績枚数", true), ("実績重量", true),
    ("作業者", false), ("用途名", false), ("納入先", false), ("どこから", false),
];

/// 当たった明細1行
pub struct Hit {
    pub head: Head,
    pub row_no: i64,
    /// [`DETAIL`] の順
    pub cells: [String; 12],
    pub source: &'static str,
    /// この端末の行か
    pub local: bool,
}

/// 探すロットと期間
#[derive(Clone)]
pub struct Wanted {
    pub lot: String,
    pub start: NaiveDate,
    pub end: NaiveDate,
}

/// ロット№を比べる形に(全角・小文字・区切りを揃えて、7文字まで)
pub fn tidy_lot(text: &str) -> String {
    nfkc(strip(text)).to_uppercase().chars().filter(char::is_ascii_alphanumeric).take(LOT_LENGTH).collect()
}

pub fn day_of(text: &str) -> Option<NaiveDate> {
    Date::parse(text).map(to_chrono)
}

struct Query {
    wanted: Wanted,
    /// 選んだライン。`*` は全ライン
    line: String,
}

impl Query {
    fn of(payload: &J, own: &str) -> Checked<Self> {
        let t = |name: &str| strip(&text_or_empty(&payload[name])).to_string();
        let line = match t("line") {
            l if l.is_empty() => own.to_string(),
            l if l == ALL || known(own).contains(&l) => l,
            l => return Err(BadRequest(format!("ライン「{l}」は選べません。欄の中から選んでください"), "line", 422)),
        };
        let lot = tidy_lot(&t("lot"));
        if lot.is_empty() {
            let why = if t("lot").is_empty() { "ロット№を入れてください(頭の数桁だけでも探せます)" } else { "ロット№は英数字で入れてください(全角でもかまいません)" };
            return Err(BadRequest(why.into(), "lot", 422));
        }
        let date = |name: &'static str| {
            let text = t(name);
            let refuse = |why: &str| BadRequest(why.into(), name, 400);
            if text.is_empty() { Err(refuse("開始日と終了日を入れてください")) } else { iso_date(&text).ok_or_else(|| refuse("日付は yyyy-mm-dd の形式で入れてください")) }
        };
        let (start, end) = (date("start")?, date("end")?);
        in_order(start, end)?;
        Ok(Self { wanted: Wanted { lot, start, end }, line })
    }

    fn all_lines(&self) -> bool {
        self.line == ALL
    }
    fn label(&self) -> String {
        if self.all_lines() { "全ライン".into() } else { line_names::label(&self.line, "") }
    }
    fn note(&self) -> String {
        let w = &self.wanted;
        format!("{} 〜 {} / {} / ロット№ {}…", w.start, w.end, self.label(), w.lot)
    }
}

/// 選べるライン
fn known(own: &str) -> Vec<String> {
    let mut lines: Vec<String> = DEFINITIONS.iter().map(|d| d.official.into()).collect();
    if !own.is_empty() && !lines.iter().any(|l| l == own) {
        lines.insert(0, own.into());
    }
    lines
}

/// 手元か控えの、当たった行。見出しは期間のぶん全部(打ち直して当たらなくなったページも知るため)
fn stored(store: &Store, wanted: &Wanted, line: &str) -> Done<(HashMap<PageKey, Head>, Vec<Hit>)> {
    let heads = store.heads_between(day(&wanted.start.to_string())?, day(&wanted.end.to_string())?, line)?;
    if heads.is_empty() {
        return Ok((heads, Vec::new()));
    }
    let rows = store.lot_rows(line, &DETAIL.map(|d| d.0))?;
    let hits = rows.into_iter().filter(|(_, _, cells)| tidy_lot(&cells[0]).starts_with(&wanted.lot))
        .filter_map(|(key, row_no, cells)| Some(Hit { head: heads.get(&key)?.clone(), row_no, cells, source: "", local: true })).collect();
    Ok((heads, hits))
}

struct Gathered {
    found: Vec<Hit>,
    shared: Readout,
    /// 控えを読めたか
    backup_read: bool,
    backup_missing: Vec<String>,
    backup_denied: bool,
}

fn gather(given: &J, store: &Store, query: &Query, shared: &Shared, own: &str, editor: bool) -> Done<Gathered> {
    let lines = if query.all_lines() { known(own) } else { vec![query.line.clone()] };
    let (mut pages, mut found) = (HashSet::new(), Vec::new());
    for line in &lines {
        let (heads, hits) = stored(store, &query.wanted, line)?;
        pages.extend(heads.into_keys());
        found.extend(hits);
    }
    let mut read = shared.lot_rows(&lines, &query.wanted);
    let sent: HashSet<PageKey> = read.rows.iter().map(|h| h.head.key()).collect();
    for hit in &mut found {
        hit.source = if hit.head.dirty { "この端末・未送信" } else if sent.contains(&hit.head.key()) { "共有" } else { "この端末" };
    }
    found.extend(std::mem::take(&mut read.rows).into_iter().filter(|h| !pages.contains(&h.head.key())));
    let mut out = Gathered { found, shared: read, backup_read: false, backup_missing: Vec::new(), backup_denied: false };
    if out.shared.status == Status::Ok {
        return Ok(out);
    }
    for line in lines.iter().filter(|l| *l != own) {
        if !editor {
            out.backup_denied = true;
            continue;
        }
        let places = &given["backups"][line.as_str()]["places"];
        let read = any_there(places).and_then(|there| if there { stored(&Store::look(first_file(places))?, &query.wanted, line).map(Some) } else { Ok(None) });
        match read {
            Ok(Some((_, hits))) => {
                out.backup_read = true;
                out.found.extend(hits.into_iter().filter(|h| !pages.contains(&h.head.key())).map(|h| Hit { source: if h.head.dirty { "控え・未送信" } else { "控え" }, local: false, ..h }));
            }
            Ok(None) => out.backup_missing.push(line_names::label(line, "")),
            Err(why) => {
                log::error(NAME, &format!("{line} の控えを読めませんでした(ロットを探す): {why}"));
                out.backup_missing.push(line_names::label(line, ""));
            }
        }
    }
    Ok(out)
}

/// 「探した範囲」と、読めなかった所の知らせ
fn words(g: &Gathered, shared: &Shared) -> (String, String) {
    if g.shared.status == Status::Ok {
        return ("探した範囲: 共有の日報データ(各 PC が「共有へ保存」で送った行)と、この端末のまだ送っていない行(打ちかけを含む)".into(), String::new());
    }
    let what = if g.backup_read { "この端末と控えの分だけ" } else { "この端末の分だけ" };
    let why = if g.shared.detail.is_empty() { String::new() } else { format!("(詳しく: {})", g.shared.detail) };
    let mut notes = vec![format!("{}、{what}探しました{why}", shared.reason(g.shared.status))];
    if !g.backup_missing.is_empty() {
        notes.push(format!("控えが無い・開けないライン: {}", g.backup_missing.join("・")));
    }
    if g.backup_denied {
        notes.push("ほかのラインの控えは、アクセス権限の表で Administrator の PC か管理者モードのときだけ読みます".into());
    }
    (format!("探した範囲: この端末に保存した行{}", if g.backup_read { "と、ほかのラインの控え" } else { "" }), notes.join("\n"))
}

fn clock(hour: &str, minute: &str) -> String {
    let (hour, minute) = (strip(hour), strip(minute));
    if hour.is_empty() && minute.is_empty() {
        return String::new();
    }
    let number = |t: &str| if t.is_empty() { Some(0) } else { py_int(t) };
    match (number(hour), number(minute)) {
        (Some(h), Some(m)) => format!("{h}:{m:02}"),
        _ => format!("{hour}:{minute}"),
    }
}

fn row(h: &Hit) -> Vec<String> {
    let [lot, zai, siz, ken, kz, kh, sz, sh, con, wei, use_name, customer] = &h.cells;
    let source = format!("{}{}", h.source, if h.head.test { "・テスト" } else { "" });
    vec![h.head.report_date.clone(), line_names::label(&h.head.line, ""), h.head.shift.clone(), h.head.page.to_string(), h.row_no.to_string(), lot.clone(), zai.clone(), siz.clone(), ken.clone(), clock(kz, kh), clock(sz, sh), con.clone(),
         wei.clone(), h.head.worker.clone(), use_name.clone(), customer.clone(), source]
}

/// 日付 → 直 → ライン → ページ → 行
fn order(h: &Hit) -> (Option<NaiveDate>, (usize, &str), usize, &str, i64, i64) {
    let head = &h.head;
    (day_of(&head.report_date), shift_key(&head.shift), DEFINITIONS.iter().position(|d| d.official == head.line).unwrap_or(DEFINITIONS.len()), &head.line, head.page, h.row_no)
}

pub fn search(given: &J, now: NaiveDateTime) -> Done<J> {
    let own = text(given, "own_line");
    let query = match Query::of(&given["payload"], own) {
        Ok(query) => query,
        Err(why) => return Ok(answer(Err(why))),
    };
    let (editor, limit, at) = (given["editor"] == true, given["most"].as_u64().unwrap_or(200) as usize, &given["shared"]);
    let shared = Shared {
        place: first_file(&at["places"]).into(), shown: text(at, "shown").into(), header: text(at, "header").into(), detail: text(at, "detail").into(),
        seconds: at["seconds"].as_f64().unwrap_or(8.0), cap: at["cap"].as_u64().unwrap_or(2000) as usize,
    };
    let mut g = gather(given, &Store::open(first_file(&given["places"]))?, &query, &shared, own, editor)?;
    g.found.sort_by(|a, b| order(a).cmp(&order(b)));
    let (total, lot) = (g.found.len(), &query.wanted.lot);
    let kinds = |make: &dyn Fn(&Hit) -> String| g.found.iter().map(make).collect::<HashSet<_>>().len();
    let summary = if total == 0 { String::new() } else {
        let lines = if query.all_lines() { format!("・{}ライン", kinds(&|h| h.head.line.clone())) } else { String::new() };
        format!("{lot} で始まるロット: {total}行{}({}ロット・{}直{lines})", if g.shared.truncated { "以上" } else { "" }, kinds(&|h| tidy_lot(&h.cells[0])), kinds(&|h| format!("{}\t{}\t{}", h.head.report_date, h.head.line, h.head.shift)))
    };
    let warning = if g.shared.truncated {
        format!("共有で当たった行が {}行を超えたので、そこで読むのをやめました(出ている行が期間の頭からとは限りません)。ロット№の桁を増やすか、期間を絞ってください", shared.cap)
    } else if total > limit {
        format!("当たった行が {total}行 あり、多すぎるので先の {limit}行だけ出しています。ロット№の桁を増やすか、期間を絞ってください")
    } else if total == 0 {
        format!("{lot} で始まるロットの行は、{} にはありません(期間を広げる{}か、ロット№の桁を減らしてください)", query.note(), if query.all_lines() { "" } else { "、ラインを「全ライン」に" })
    } else {
        String::new()
    };
    let (scope, notice) = words(&g, &shared);
    let shown = &g.found[..total.min(limit)];
    let (columns, numeric) = COLUMNS.iter().map(|(name, number)| (name.to_string(), *number)).unzip();
    let table = Table { key: "lot_search", title: "ロットを探す".into(), note: query.note(), columns, numeric, rows: shown.iter().map(row).collect(), row_marks: vec![], empty: format!("{lot} で始まるロットの行は、この期間にありません") };
    let hits: Vec<J> = shown.iter().map(|h| {
        let Head { report_date, line, shift, page, .. } = &h.head;
        json!({"report_date": report_date, "line": line, "shift": shift, "page": page, "row_no": h.row_no, "lot": h.cells[0], "source": h.source, "recall_path": if h.local && line == own { RECALL_LOCAL } else { RECALL_BACKUP },
               "where": format!("{report_date} {} {shift} {page}ページ {}行目", line_names::label(line, ""), h.row_no)})
    }).collect();
    Ok(answer(Ok(json!({
        "lot": lot, "line": query.line, "line_label": query.label(), "all_lines": query.all_lines(), "start": query.wanted.start.to_string(), "end": query.wanted.end.to_string(), "table": table.json(), "hits": hits, "total": total,
        "too_many": total > limit, "limit": limit, "summary": summary, "warning": warning, "notice": notice, "scope": scope, "shared": g.shared.status.code(),
        "recall": {"allowed": editor, "path": if query.line == own { RECALL_LOCAL } else { RECALL_BACKUP }}, "generated_at": now.format("%H:%M").to_string(),
    }))))
}
