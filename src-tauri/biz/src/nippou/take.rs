//! 過去の日報を取り込む(CSV・印刷フォーマットの xlsx)。元: `logic/csv_import.py` `services/csv_import.py`
//!
//! 列は、並びではなく見出しの名前で合わせる。同じページが手元にあれば、置き換える

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use nippou_core::csv::DETAIL_FIELDS;
use nippou_core::sheet::{self, Head, ShiftStarts};
use nippou_core::xlsx::read_sheets;
use nippou_core::{lines, sheet::SHIFT_BANDS};
use serde_json::{json, Value as J};

use super::desk::Desk;
use super::entry::checks::{Page, Row, CELLS};
use super::entry::grid::split_reasons;
use super::lots::day_of;
use super::progress::Step;
use super::shift::{parse_hhmm, BASE};
use super::store::{Done, Key, PageKey, Store};
use crate::access_bridge::csv_rows;
use crate::inspection::words::cp932;
use crate::line_names::{label, upgrade};
use crate::log;
use crate::pynum::{format_g, py_float, strip};
use crate::pyos::{self, file_name};
use crate::pystr::nfkc;

const NAME: &str = "nippou.services.csv_import";
const CSV_LOG: &str = "nippou.reporting.csv_export";
const CSV_PER_DAY: usize = 3;
const NEEDED: [&str; 3] = ["日付", "ライン", "直"];
const SHIFTS: [(&str, &str); 12] = [
    ("1", "1直"), ("1直", "1直"), ("一直", "1直"), ("2", "2直"), ("2直", "2直"), ("二直", "2直"), ("3", "3直"), ("3直", "3直"), ("三直", "3直"), ("日勤", "日勤"), ("昼", "日勤"), ("日", "日勤"),
];
/// 明細CSV の見出しの並び([`DETAIL_FIELDS`])に当たる欄
const FIELDS: [&str; 44] = [
    "日付", "ライン", "直", "ページ", "行", "keisu", "lot", "zai", "siz", "ken", "kz", "kh", "sz", "sh", "hit", "ai", "mai", "tut", "vc", "et", "s", "th", "ss", "ths", "sth", "tht", "con", "wei", "tim", "uni",
    "others1", "others2", "others3", "others4", "others5", "others6", "worker", "day_shift", "reason", "hiki_no", "s4", "th4", "s5", "th5",
];
/// 別の呼び名
const ALIASES: [(&str, &str); 31] = [
    ("報告日", "日付"), ("作業日", "日付"), ("年月日", "日付"), ("設備", "ライン"), ("ライン名", "ライン"), ("勤務", "直"), ("直別", "直"), ("頁", "ページ"), ("頁番号", "ページ"), ("ページ番号", "ページ"), ("行番号", "行"), ("行no", "行"),
    ("lotno", "lot"), ("ロットno", "lot"), ("ロット番号", "lot"), ("材質", "zai"), ("調質", "zai"), ("寸法", "siz"), ("製品寸法", "siz"), ("厚幅丈", "siz"), ("検入", "ken"), ("人数", "hit"), ("作業人数", "hit"), ("合紙有無", "ai"),
    ("包装仕様no", "others4"), ("包装仕様", "others4"), ("コイル横割", "others6"), ("理由", "reason"), ("コメント", "reason"), ("係数lot数", "keisu"), ("係数処理lot数", "keisu"),
];
const MORE: [(&str, &str); 1] = [("単重kg", "uni")];

/// 見出しを揃える(全角半角・大文字小文字・区切りの字)
fn fold(text: &str) -> String {
    nfkc(text).to_lowercase().chars().filter(|c| !" 　\t()（）[]【】・/／,、.。_-‐―ー:：".contains(*c)).collect()
}

static COLUMNS: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| {
    let mut table: HashMap<String, &str> = DETAIL_FIELDS.iter().zip(FIELDS).map(|(head, field)| (fold(head), field)).collect();
    for (alias, field) in ALIASES.iter().chain(&MORE) {
        table.entry(fold(alias)).or_insert(field);
    }
    table
});

fn shift_of(text: &str) -> &'static str {
    let find = |t: &str| SHIFTS.iter().find(|s| s.0 == t).map(|s| s.1);
    find(strip(text)).or_else(|| find(&fold(strip(text)))).unwrap_or("")
}

/// `int(float(text))`。数でなければ `plain`
fn whole(text: &str, plain: i64) -> Done<i64> {
    match py_float(text).filter(|v| !v.is_nan()) {
        Some(v) if v.is_infinite() => Err("cannot convert float infinity to integer".into()),
        found => Ok(found.map_or(plain, |v| v as i64)),
    }
}

/// 1ページと、その鍵
pub(super) struct Paper {
    pub key: PageKey,
    pub page: Page,
}

impl Paper {
    fn label(&self) -> String {
        let (date, line, shift, page) = &self.key;
        format!("{date} {} {shift} {page}ページ", label(line, ""))
    }
    fn shift(&self) -> Key {
        (self.key.0.clone(), self.key.1.clone(), self.key.2.clone())
    }
}

/// 読めなかった行。(行, わけ, ロット)
type Problem = (usize, String, String);

#[derive(Default)]
struct Parsed {
    papers: Vec<Paper>,
    problems: Vec<Problem>,
    missing: Vec<&'static str>,
    rows_read: usize,
    notes: Vec<String>,
}

impl Parsed {
    fn failed(row: usize, why: String) -> Self {
        Self { problems: vec![(row, why, String::new())], ..Self::default() }
    }
    fn ok(&self) -> bool {
        self.missing.is_empty() && !self.papers.is_empty()
    }
    fn rows(&self) -> usize {
        self.papers.iter().map(|p| p.page.rows.len()).sum()
    }
}

fn row_problem(get: &impl Fn(&str) -> String) -> Option<String> {
    let (date, shift) = (get("日付"), get("直"));
    if date.is_empty() {
        Some("日付がありません".into())
    } else if day_of(&date).is_none() {
        Some(format!("日付が読めません: {date}"))
    } else if get("ライン").is_empty() {
        Some("ラインがありません".into())
    } else {
        shift_of(&shift).is_empty().then(|| format!("直が読めません: {shift}"))
    }
}

/// 見出しと行の CSV を読む
fn parse_csv(text: &str) -> Done<Parsed> {
    let (mut found, mut rows) = (Parsed::default(), csv_rows(text).into_iter());
    let Some(head) = rows.next() else { return Ok(Parsed::failed(0, "ファイルが空です".into())) };
    let columns: Vec<(usize, &str)> = head.iter().enumerate().filter_map(|(i, name)| Some((i, *COLUMNS.get(&fold(name))?))).collect();
    found.missing = NEEDED.into_iter().filter(|n| !columns.iter().any(|c| c.1 == *n)).collect();
    if !found.missing.is_empty() {
        return Ok(found);
    }
    for (number, row) in (2..).zip(rows) {
        if row.iter().all(|cell| strip(cell).is_empty()) {
            continue;
        }
        found.rows_read += 1;
        // 同じ欄の列が2つあれば、後ろの列
        let values: HashMap<&str, &str> = columns.iter().map(|(i, field)| (*field, row.get(*i).map_or("", |c| strip(c)))).collect();
        let get = |name: &str| values.get(name).copied().unwrap_or("").to_string();
        if let Some(why) = row_problem(&get) {
            found.problems.push((number, why, get("lot")));
            continue;
        }
        let inside = |f: &&&str| !NEEDED.contains(*f) && !["ページ", "行", "worker", "day_shift", "reason", "hiki_no"].contains(*f);
        if FIELDS.iter().filter(inside).all(|f| get(f).is_empty()) {
            continue;
        }
        let key = (get("日付"), upgrade(&get("ライン")), shift_of(&get("直")).to_string(), whole(&get("ページ"), 1)?);
        let at = found.papers.iter().position(|p| p.key == key).unwrap_or_else(|| {
            found.papers.push(Paper { page: Page { page: key.3, head: vec![String::new(); 7], rows: Vec::new() }, key: key.clone() });
            found.papers.len() - 1
        });
        let page = &mut found.papers[at].page;
        for (i, name) in [(0, "worker"), (1, "day_shift"), (6, "reason")] {
            if page.head[i].is_empty() {
                page.head[i] = get(name);
            }
        }
        let cells = CELLS.iter().map(|n| (n.to_string(), if *n == "reason" { String::new() } else { get(&n.to_lowercase()) })).collect();
        page.rows.push(Row { page: key.3, row_no: whole(&get("行"), page.rows.len() as i64 + 1)?, cells });
    }
    for paper in &mut found.papers {
        let by_row = split_reasons(&paper.page.head[6]);
        for row in &mut paper.page.rows {
            if let Some(text) = by_row.get(&row.row_no).filter(|t| !t.is_empty()) {
                row.cells.insert("reason".into(), text.clone());
            }
        }
    }
    Ok(found)
}

fn csv_text(raw: &[u8]) -> Option<String> {
    let plain = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    String::from_utf8(plain.to_vec()).ok().or_else(|| cp932(raw))
}

fn is_book(name: &str) -> bool {
    let name = name.to_lowercase();
    [".xlsx", ".xlsm"].iter().any(|e| name.strip_suffix(e).is_some_and(|stem| !stem.is_empty()))
}

/// 取り込むファイル。`source` は画面に出す道
pub(super) struct Given<'a> {
    pub source: String,
    pub name: String,
    pub raw: &'a [u8],
}

impl Given<'_> {
    fn book(&self) -> bool {
        is_book(&self.name)
    }
    /// 印刷フォーマットの頭と、入れる先のライン(選んでいなければ、シートから当てる)
    fn head(&self, line: &str) -> (Head, String) {
        let head = read_sheets(self.raw).ok().and_then(|s| s.first().map(sheet::read_head)).unwrap_or_default();
        let line = if line.is_empty() { lines::guess(&head.line_text).unwrap_or("").to_string() } else { line.into() };
        (head, line)
    }
    fn sheet(&self, line: &str, starts: &ShiftStarts) -> Parsed {
        let sheets = match read_sheets(self.raw) {
            Ok(found) => found,
            Err(e) => return Parsed::failed(0, e.to_string()),
        };
        let first = &sheets[0];
        let got = sheet::parse(first, line, starts);
        let inside = |n: &u32| SHIFT_BANDS.iter().any(|b| (b.1..=b.2).contains(n));
        let papers = got.pages.into_iter().map(|p| {
            let key = (p.report_date, p.line, p.shift, i64::from(p.page));
            let rows = p.details.iter().map(|d| {
                let mut cells: HashMap<String, String> = CELLS.iter().map(|n| (n.to_string(), String::new())).collect();
                for (name, text) in d.fields() {
                    if let Some(cell) = CELLS.iter().find(|n| n.eq_ignore_ascii_case(name)) {
                        cells.insert(cell.to_string(), text.into());
                    }
                }
                Row { page: key.3, row_no: d.row_no.into(), cells }
            }).collect();
            let mut head = vec![String::new(); 7];
            head[0] = p.worker;
            Paper { page: Page { page: key.3, head, rows }, key }
        }).collect();
        Parsed {
            papers, notes: got.notes, missing: Vec::new(),
            rows_read: if got.problems.is_empty() { first.rows().keys().filter(|n| inside(n)).count() } else { 0 },
            problems: got.problems.into_iter().map(|p| (p.row as usize, p.reason, String::new())).collect(),
        }
    }
    fn read(&self, line: &str, starts: &ShiftStarts) -> Done<(Parsed, Option<Head>, String)> {
        let line = upgrade(strip(line));
        if self.book() {
            let (head, line) = self.head(&line);
            return Ok((self.sheet(&line, starts), Some(head), line));
        }
        let mut found = match csv_text(self.raw) {
            Some(text) => parse_csv(&text)?,
            None => Parsed::failed(0, "文字コードが読めません(BOM付きUTF-8 か cp932 で保存してください)".into()),
        };
        if !line.is_empty() {
            found.papers.iter_mut().for_each(|p| p.key.1 = line.clone());
        }
        Ok((found, None, line))
    }
}

struct Target {
    label: String,
    rows: usize,
    had: Option<usize>,
}

/// 下見
pub(super) struct Preview {
    parsed: Parsed,
    targets: Vec<Target>,
    source: String,
    line: String,
    head: Option<Head>,
    csv_dir: String,
    /// 前の取り込みで増えていたページ(消す)
    stale: Vec<PageKey>,
}

impl Preview {
    pub fn ok(&self) -> bool {
        self.parsed.ok()
    }
    fn replacing(&self) -> usize {
        self.targets.iter().filter(|t| t.had.is_some()).count()
    }
    fn days(&self) -> BTreeSet<(&str, &str)> {
        self.parsed.papers.iter().map(|p| (p.key.0.as_str(), p.key.1.as_str())).collect()
    }
    fn message(&self) -> String {
        let p = &self.parsed;
        if !p.missing.is_empty() {
            return format!("見出しが足りません({})。1行目に見本の見出しを入れてください", p.missing.join(" / "));
        }
        if self.targets.is_empty() {
            return p.problems.first().map_or_else(|| "入れられる行がありませんでした".into(), |f| f.1.clone());
        }
        let mut text = format!("{}ページ {}行 を入れます", self.targets.len(), p.rows());
        if self.replacing() > 0 {
            text += &format!("。うち {}ページ は今あるものを置き換えます", self.replacing());
        }
        if !self.stale.is_empty() {
            let some: Vec<String> = self.stale.iter().take(5).map(|k| format!("{} {} {}ページ", k.0, k.2, k.3)).collect();
            text += &format!("。前の取り込みで増えていた {}ページ({}{})は消します", self.stale.len(), some.join("・"), if self.stale.len() > 5 { " …" } else { "" });
        }
        if !p.notes.is_empty() {
            text += &format!("。{}", p.notes.join(" / "));
        }
        if !p.problems.is_empty() {
            text += &format!("(読めなかった行が {}行)", p.problems.len());
        }
        let days = self.days().len();
        text + &format!("。集計CSVも {days}日ぶん({}本)を {} のライン名/集計/年月/日 のフォルダへ出します", days * CSV_PER_DAY, self.csv_dir)
    }
    pub fn json(&self) -> J {
        let p = &self.parsed;
        json!({"ok": self.ok(), "source": self.source, "message": self.message(), "line": self.line,
            "sheet": self.head.as_ref().map(|h| json!({"report_date": h.report_date, "line_text": h.line_text, "worker": h.worker, "sheet_name": h.sheet_name})),
            "targets": self.targets.iter().map(|t| json!({"label": t.label, "rows": t.rows, "replaces": t.had.is_some(), "existing_rows": t.had.unwrap_or(0)})).collect::<Vec<_>>(),
            "replacing": self.replacing(), "stale": self.stale.iter().map(|k| json!({"report_date": k.0, "line": k.1, "shift": k.2, "page": k.3})).collect::<Vec<_>>(),
            "csv_dir": self.csv_dir, "csv_days": self.days().iter().map(|d| json!({"report_date": d.0, "line": d.1})).collect::<Vec<_>>(),
            "rows_read": p.rows_read, "pages": p.papers.iter().map(Paper::label).collect::<Vec<_>>(), "row_count": p.rows(), "missing_columns": p.missing,
            "problems": p.problems.iter().map(|(row, reason, text)| json!({"row": row, "reason": reason, "text": text})).collect::<Vec<_>>(), "notes": p.notes})
    }
}

/// 取り込んだ結果
#[derive(Default)]
pub(super) struct Taken {
    pub pages: usize,
    rows: usize,
    replaced: usize,
    removed: usize,
    summaries: usize,
    synced: bool,
    failed: Vec<(String, String)>,
    pub csv: Written,
    csv_dir: String,
}

/// 書いた集計CSV
#[derive(Default)]
pub(super) struct Written {
    pub days: usize,
    files: usize,
    pub failed: Vec<(String, String)>,
}

impl Taken {
    fn message(&self) -> String {
        if self.pages == 0 {
            return "入れるものがありませんでした".into();
        }
        let mut text = format!("{}ページ {}行 を取り込みました", self.pages, self.rows);
        if self.replaced > 0 {
            text += &format!("(うち {}ページ は置き換え)", self.replaced);
        }
        if self.removed > 0 {
            text += &format!("。前の取り込みで増えていた {}ページ は消しました", self.removed);
        }
        text += if self.synced { "。共有へは送りません" } else { "。共有へは送ります" };
        if self.csv.days > 0 {
            text += &format!("。集計CSVは {}日ぶん {}本を {} に出しました", self.csv.days, self.csv.files, self.csv_dir);
        }
        if !self.csv.failed.is_empty() {
            text += &format!(" ── ただし {}日ぶんのCSVは出せませんでした(日報は入っています)", self.csv.failed.len());
        }
        if !self.failed.is_empty() {
            text += &format!(" ── 入らなかったものが {}ページあります", self.failed.len());
        }
        text
    }
    pub fn json(&self) -> J {
        json!({"pages": self.pages, "rows": self.rows, "replaced": self.replaced, "summaries": self.summaries, "marked_synced": self.synced, "failed": self.failed, "csv_days": self.csv.days,
            "csv_files": self.csv.files, "csv_dir": self.csv_dir, "csv_failed": self.csv.failed, "message": self.message()})
    }
}

/// ファイル名の日付
fn name_date(name: &str) -> Option<chrono::NaiveDate> {
    static FORM: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(20\d{2})[.\-_年](\d{1,2})[.\-_月](\d{1,2})").unwrap());
    let found = FORM.captures(name)?;
    let n = |i: usize| crate::pynum::py_int(&found[i]);
    chrono::NaiveDate::from_ymd_opt(n(1)? as i32, n(2)? as u32, n(3)? as u32)
}

/// 同じ作業日のファイルが何本もあるとき、中身の少ないほう。(名前 → わけ)
pub(super) fn losers<'a>(files: impl Iterator<Item = &'a Given<'a>>, line: &str) -> HashMap<String, String> {
    let (line, mut scores) = (upgrade(strip(line)), Vec::<(&str, (String, String), (f64, usize))>::new());
    let mut best = HashMap::<(String, String), ((f64, usize), &str)>::new();
    for file in files.filter(|f| f.book()) {
        let (head, target) = file.head(&line);
        let parsed = file.sheet(if target.is_empty() { "?" } else { &target }, &ShiftStarts::default());
        if !parsed.ok() {
            continue;
        }
        let total = parsed.papers.iter().flat_map(|p| &p.page.rows).fold(0.0, |sum, r| sum + py_float(r.get("CON")).unwrap_or(0.0));
        let (key, score) = ((head.report_date, target), (total, parsed.rows()));
        if best.get(&key).is_none_or(|b| score >= b.0) {
            best.insert(key.clone(), (score, &file.name));
        }
        scores.push((&file.name, key, score));
    }
    scores.into_iter().filter(|(name, key, _)| best[key].1 != *name).map(|(name, key, (total, rows))| {
        let ((most, lines), winner) = &best[&key];
        (name.to_string(), format!("同じ作業日({})のファイル「{winner}」のほうが中身が多い(このファイル {}枚 {rows}行 / あちら {}枚 {lines}行)ので、こちらは入れませんでした", key.0, format_g(total, 6), format_g(*most, 6)))
    }).collect()
}

/// 1・2・3直の始まり(ラインを決めた行は見ない)
pub(super) fn shift_starts(store: &Store) -> ShiftStarts {
    let Ok(rows) = store.shift_rows() else { return ShiftStarts::default() };
    let mut out = ShiftStarts::default();
    for (slot, (key, _, start, _)) in out.0.iter_mut().zip(BASE) {
        let own = rows.iter().rev().find(|r| r.lines.is_empty() && r.key == key).filter(|r| parse_hhmm(&r.end).is_some()).and_then(|r| parse_hhmm(&r.start));
        let found = own.or_else(|| parse_hhmm(start)).unwrap_or_default();
        *slot = chrono::Timelike::num_seconds_from_midnight(&found) / 60;
    }
    out
}

impl Desk {
    pub(super) fn preview(&self, given: &Given, line: &str) -> Done<Preview> {
        self.jobs.step(Step { phase: "read", label: Some(&given.name), ..Step::default() });
        let store = self.store()?;
        let (mut parsed, head, line) = given.read(line, &shift_starts(&store))?;
        let (mut targets, mut stale) = (Vec::new(), Vec::new());
        if parsed.ok() && given.book() {
            if let (Some(named), Some(h)) = (name_date(&given.name), &head) {
                if day_of(&h.report_date).is_some_and(|d| d != named) {
                    parsed.notes.push(format!("ファイル名の日付({})とシートの作業日({1})が違います。シートの作業日({1})として入れます", named.format("%Y.%m.%d"), h.report_date));
                }
            }
            let notes = shrinks(&store, &parsed.papers)?;
            parsed.notes.extend(notes);
            stale = left_over(&store, &parsed.papers)?;
        }
        if parsed.ok() {
            for paper in &parsed.papers {
                targets.push(Target { label: paper.label(), rows: paper.page.rows.len(), had: store.entry_page(&paper.key)?.map(|p| p.rows.len()) });
            }
        }
        Ok(Preview { parsed, targets, source: given.source.clone(), line, head, csv_dir: self.conf.report_dir().display().to_string(), stale })
    }

    /// 取り込む。`synced` なら、共有へは送らない
    pub(super) fn take_in(&self, given: &Given, line: &str, synced: bool) -> Done<(Preview, Taken)> {
        let found = self.preview(given, line)?;
        let mut out = Taken { synced, csv_dir: found.csv_dir.clone(), ..Taken::default() };
        if !found.ok() {
            return Ok((found, out));
        }
        let mut touched = BTreeSet::new();
        self.jobs.step(Step { phase: "write", total: Some(found.parsed.papers.len()), ..Step::default() });
        for (paper, target) in found.parsed.papers.iter().zip(&found.targets) {
            let label = paper.label();
            self.jobs.step(Step { label: Some(&label), ..Step::default() });
            let put = self.save_sheet(&paper.key, &paper.page, None, false).and_then(|_| if synced { self.mark_synced(std::slice::from_ref(&paper.key)) } else { Ok(()) });
            if let Err(e) = put {
                log::error(NAME, &format!("取り込みに失敗しました: {label}\n{e}"));
                out.failed.push((label, e));
                continue;
            }
            out.pages += 1;
            out.rows += paper.page.rows.len();
            out.replaced += usize::from(target.had.is_some());
            touched.insert(paper.shift());
            self.jobs.step(Step { done: Some(out.pages + out.failed.len()), ..Step::default() });
        }
        for key in &found.stale {
            match self.delete_page(key) {
                Ok(gone) => {
                    if gone {
                        out.removed += 1;
                        touched.insert((key.0.clone(), key.1.clone(), key.2.clone()));
                    }
                }
                Err(e) => {
                    log::error(NAME, &format!("古いページを消せませんでした: {}\n{e}", super::store::page_text(key)));
                    out.failed.push((format!("{} {} {}ページ(消す)", key.0, key.2, key.3), e));
                }
            }
        }
        self.jobs.step(Step { phase: "summary", total: Some(touched.len()), ..Step::default() });
        for (done, key) in (1..).zip(&touched) {
            self.jobs.step(Step { done: Some(done), label: Some(&[&*key.0, &key.1, &key.2].join(" ")), ..Step::default() });
            match self.refresh_shift(key) {
                Ok(made) => out.summaries += usize::from(made),
                Err(e) => log::error(NAME, &format!("取り込んだ直の集計を作れませんでした: {}\n{e}", super::store::shift_text(key))),
            }
        }
        let days: Vec<(String, String)> = touched.into_iter().map(|k| (k.0, k.1)).collect::<BTreeSet<_>>().into_iter().collect();
        self.jobs.step(Step { phase: "csv", total: Some(days.len()), ..Step::default() });
        self.put_days(&mut out.csv, &days);
        if synced {
            self.put_copies(&mut out.csv, &days);
        }
        log::info(NAME, &format!("取り込み: {}ページ {}行 (置き換え {} / 集計 {} / CSV {}日 {}本 / 共有へ送らない={})", out.pages, out.rows, out.replaced, out.summaries, out.csv.days, out.csv.files, if synced { "True" } else { "False" }));
        Ok((found, out))
    }

    /// 正式な出力先へ、日ごとの集計CSV
    pub(super) fn put_days(&self, out: &mut Written, days: &[(String, String)]) {
        let base = self.conf.report_dir();
        for (done, (date, line)) in (1..).zip(days) {
            self.jobs.step(Step { done: Some(done), label: Some(&format!("{date} {}", label(line, ""))), ..Step::default() });
            match self.put_day(date, line, &base) {
                Ok(_) => {
                    out.days += 1;
                    out.files += CSV_PER_DAY;
                }
                Err(e) => {
                    log::error(NAME, &format!("取り込んだ日の集計CSVを出せませんでした: {date}/{line}\n{e}"));
                    out.failed.push((format!("{date} {line}"), e));
                }
            }
        }
    }
    /// 2つ目の出力先へ
    pub(super) fn put_copies(&self, out: &mut Written, days: &[(String, String)]) {
        for base in self.extra_dirs() {
            for (date, line) in days {
                if let Err(e) = self.put_day(date, line, &base) {
                    log::error(CSV_LOG, &format!("集計CSVを2つ目の出力先へ書けませんでした: {}\n{e}", base.display()));
                    out.failed.push((format!("{date} {}(2つ目 {})", label(line, ""), base.display()), e));
                }
            }
        }
    }

    /// 見本の見出しだけの CSV を置く
    pub(super) fn put_sample(&self) -> Result<PathBuf, (PathBuf, String)> {
        let path = self.conf.report_dir().join("取り込みの見本.csv");
        let body = format!("\u{feff}{}\r\n", DETAIL_FIELDS.join(","));
        let put = pyos::make_dirs(path.parent().unwrap_or(Path::new(""))).and_then(|()| std::fs::write(&path, body).map_err(|e| pyos::open_text(&e, &path)));
        put.map(|()| path.clone()).map_err(|e| (path, e))
    }
}

/// 同じ直の、取り込む最後のページより後ろのページ
fn left_over(store: &Store, papers: &[Paper]) -> Done<Vec<PageKey>> {
    let mut most: BTreeMap<Key, i64> = BTreeMap::new();
    for p in papers {
        let top = most.entry(p.shift()).or_default();
        *top = p.key.3.max(*top);
    }
    let mut out = Vec::new();
    for (key, top) in most {
        out.extend(store.page_numbers(&key)?.into_iter().filter(|p| *p > top).map(|p| (key.0.clone(), key.1.clone(), key.2.clone(), p)));
    }
    Ok(out)
}

/// 入れると枚数が減る日の知らせ
fn shrinks(store: &Store, papers: &[Paper]) -> Done<Vec<String>> {
    let mut days: BTreeMap<(&str, &str), (f64, BTreeSet<Key>)> = BTreeMap::new();
    for p in papers {
        let day = days.entry((&p.key.0, &p.key.1)).or_default();
        // 足す順まで Python と同じにする(小数の端数で「減ります」が出たり出なかったりするため)
        day.0 = p.page.rows.iter().fold(day.0, |sum, r| sum + py_float(r.get("CON")).unwrap_or(0.0));
        day.1.insert(p.shift());
    }
    let mut out = Vec::new();
    for ((date, _), (new, shifts)) in days {
        let mut now = 0.0;
        for key in &shifts {
            for page in store.entry_pages(key)? {
                now += page.rows.iter().fold(0.0, |sum, r| sum + py_float(r.get("CON")).unwrap_or(0.0));
            }
        }
        if now > new {
            out.push(format!("⚠ 入れると {date} の枚数が減ります(今 {}枚 → このファイル {}枚)。同じ日の、もっと後に保存したファイルが既に入っていませんか", format_g(now, 6), format_g(new, 6)));
        }
    }
    Ok(out)
}

/// ディスクのファイルを読む
pub(super) fn load(path: &Path) -> Done<(String, Vec<u8>)> {
    Ok((file_name(path), std::fs::read(path).map_err(|e| pyos::open_text(&e, path))?))
}
