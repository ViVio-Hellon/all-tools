//! 記録(`<記録の置き場所>/kanban/記録/<年月>/kanban_記録_<PC名>_<年月日>.jsonl`)を探す・読む(元: `kanban/trace.py`・`app/routes/trace.py`)。
//! 書くのは Python だけ。

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{Datelike, Days, NaiveDate};
use serde_json::{json, Map, Value as J};

use super::stats::csv_text;
use crate::pyjson::dumps;
use crate::pynum::{is_space, py_int, repr, strip};
use crate::pyos::{self, file_name, read_text};
use crate::pystr::{casefold, head};
use crate::pytime::strptime;

pub(super) const PREFIX: &str = "kanban_記録_";
/// 前の場所に紛れていても、看板の記録として読まないもの
const OTHERS: [&str; 5] = ["nippou_", "calendar_", "inspection_", "portal_", "dbviewer_"];
const KINDS: [(&str, &str); 6] = [("error", "エラー"), ("warning", "警告"), ("refused", "断った操作"), ("operation", "操作"), ("client", "画面のエラー"), ("startup", "起動・終了")];
/// 同じ番号の記録が複数あるとき、主にする順
const PRIMARY: [&str; 6] = ["error", "client", "refused", "warning", "startup", "operation"];
const DEFAULT_KINDS: [&str; 4] = ["error", "warning", "refused", "client"];

/// 記録の置き場所。`shown` は画面に出す道、`read` は実際に読む道(Store 版の Python は書いた先が変わる)
pub struct Place {
    pub shown: PathBuf,
    pub read: PathBuf,
}

pub struct Query {
    pub since: NaiveDate,
    pub until: NaiveDate,
    pub kinds: Vec<String>,
    pub pc: String,
    pub text: String,
    pub limit: usize,
}

// ------------------------------------------------------------------ 記録の中の値
static NONE: J = J::Null;
fn get<'a>(r: &'a J, key: &str) -> Option<&'a J> {
    r.get(key)
}
/// `r.get(key) or {}`
fn part<'a>(r: &'a J, key: &str) -> &'a J {
    r.get(key).unwrap_or(&NONE)
}
fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64() != Some(0.0),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(o) => !o.is_empty(),
    }
}
fn quoted(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let body: String = s.chars().map(|c| match c {
        '\\' => "\\\\".into(),
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        c if c == q => format!("\\{c}"),
        c if c != ' ' && (c.is_control() || is_space(c)) => if (c as u32) < 0x100 { format!("\\x{:02x}", c as u32) } else { format!("\\u{:04x}", c as u32) },
        c => c.into(),
    }).collect();
    format!("{q}{body}{q}")
}
/// Python の `str(値)`
pub fn py_text(v: &J) -> String {
    match v {
        J::String(s) => s.clone(),
        other => py_repr(other),
    }
}
fn py_repr(v: &J) -> String {
    match v {
        J::Null => "None".into(),
        J::Bool(b) => if *b { "True" } else { "False" }.into(),
        J::Number(n) if n.is_f64() => repr(n.as_f64().unwrap_or(0.0)),
        J::Number(n) => n.to_string(),
        J::String(s) => quoted(s),
        J::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        J::Object(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("{}: {}", quoted(k), py_repr(v))).collect::<Vec<_>>().join(", ")),
    }
}
/// `f"{r.get(key, '')}"`
fn text(r: &J, key: &str) -> String {
    get(r, key).map_or(String::new(), py_text)
}
/// `r.get(key, "")` のまま
fn value(r: &J, key: &str) -> J {
    get(r, key).cloned().unwrap_or_else(|| "".into())
}
fn kind_label(r: &J) -> J {
    let kind = value(r, "kind");
    KINDS.iter().find(|(k, _)| kind == *k).map_or(kind.clone(), |(_, l)| (*l).into())
}
fn rank(r: &J) -> usize {
    PRIMARY.iter().position(|k| part(r, "kind") == *k).unwrap_or(9)
}
fn chain(r: &J) -> &[J] {
    part(part(r, "exception"), "chain").as_array().map_or(&[], Vec::as_slice)
}
fn cause(r: &J) -> String {
    chain(r).last().map_or(String::new(), |c| format!("{}: {}", text(c, "type"), text(c, "message")))
}

// ------------------------------------------------------------------ 場所と名前
/// 読む場所と、そこでの名前の頭。(実際の道, 画面に出す道, 頭)。新しい場所が先
pub(super) fn roots(place: &Place) -> Vec<(PathBuf, PathBuf, &'static str)> {
    let mut out = vec![(place.read.clone(), place.shown.clone(), PREFIX)];
    // いまの置き場所(…/kanban/記録)なら、前の場所(…/KanbanSystem/記録)も読む
    let old = |root: &Path| Some(root.parent()?.parent()?.join("KanbanSystem").join("記録"));
    let ours = file_name(&place.shown) == "記録" && place.shown.parent().is_some_and(|p| file_name(p) == "kanban");
    if let (true, Some(read), Some(shown)) = (ours, old(&place.read), old(&place.shown)) {
        out.push((read, shown, ""));
    }
    out
}

fn there(place: &Place) -> bool {
    roots(place).iter().any(|(read, ..)| read.exists())
}

/// 記録のファイル名から(PC名, 日付)。看板の記録の形でなければ None
pub(super) fn parse_name(name: &str, prefix: &str) -> Option<(String, NaiveDate)> {
    let name = name.strip_suffix(".jsonl")?;
    let name = if !prefix.is_empty() {
        name.strip_prefix(prefix)?
    } else if name.starts_with(PREFIX) || OTHERS.iter().any(|o| name.starts_with(o)) {
        return None;
    } else {
        name
    };
    let (pc, day) = name.rsplit_once('_')?;
    if pc.is_empty() || day.len() != 8 || !day.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((pc.into(), strptime(day, "%Y%m%d")?.date()))
}

pub(super) fn pc_tag(pc: &str) -> String {
    let (mut out, mut last) = (String::new(), false);
    for c in strip(pc).chars() {
        let bad = is_space(c) || "\\/:*?\"<>|".contains(c);
        if !(bad && last) {
            out.push(if bad { '_' } else { c });
        }
        last = bad;
    }
    if out.is_empty() { "不明なPC".into() } else { out }
}

struct Found {
    read: PathBuf,
    shown: String,
    pc: String,
}

fn named_files(place: &Place, since: NaiveDate, until: NaiveDate) -> Vec<Found> {
    let mut out = Vec::new();
    for (read, shown, prefix) in roots(place) {
        let mut month = since.with_day(1);
        while let Some(m) = month.filter(|m| *m <= until) {
            let folder = format!("{:04}{:02}", m.year(), m.month());
            for e in std::fs::read_dir(read.join(&folder)).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some((pc, _)) = parse_name(&name, prefix).filter(|(_, d)| since <= *d && *d <= until) {
                    out.push(Found { read: e.path(), shown: shown.join(&folder).join(&name).display().to_string(), pc });
                }
            }
            month = m.checked_add_months(chrono::Months::new(1));
        }
    }
    out
}

fn files(place: &Place, since: NaiveDate, until: NaiveDate, pc: &str) -> Vec<Found> {
    let mut found = named_files(place, since, until);
    if !pc.is_empty() {
        let want = pc_tag(pc);
        found.retain(|f| f.pc == want);
    }
    found.sort_by_cached_key(|f| {
        let name = file_name(&f.read);
        (name.strip_prefix(PREFIX).unwrap_or(&name).to_string(), f.shown.clone())
    });
    found
}

/// 1行 = 1件。読めない行・開けないファイルは飛ばす。文字が壊れていれば `Err`(Python も止まる)
fn read(path: &Path) -> Result<Vec<J>, String> {
    match read_text(path) {
        Ok(t) => Ok(t.split('\n').map(strip).filter(|l| !l.is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(pyos::error_text(&e, path)),
        Err(_) => Ok(Vec::new()),
    }
}

// ------------------------------------------------------------------ 探す
/// 条件に合う記録(新しい順)
pub fn search(q: &Query, place: &Place) -> Result<Vec<J>, String> {
    if !there(place) {
        return Ok(Vec::new());
    }
    let want = casefold(strip(&q.text));
    // 同じ番号の記録は、主になる1つだけ残す
    let (mut single, mut best, mut at) = (Vec::new(), Vec::<J>::new(), HashMap::<String, usize>::new());
    for f in files(place, q.since, q.until, &q.pc) {
        for r in read(&f.read)? {
            if !q.kinds.iter().any(|k| part(&r, "kind") == k) || (!want.is_empty() && !casefold(&dumps(&r)).contains(&want)) {
                continue;
            }
            let number = text(&r, "ref");
            match at.get(&number) {
                _ if !truthy(part(&r, "ref")) => single.push(r),
                None => {
                    at.insert(number, best.len());
                    best.push(r);
                }
                Some(i) if rank(&r) < rank(&best[*i]) => best[*i] = r,
                Some(_) => {}
            }
        }
    }
    single.extend(best);
    single.sort_by_cached_key(|r| std::cmp::Reverse(text(r, "at")));
    single.truncate(q.limit);
    Ok(single)
}

pub fn pcs(place: &Place, since: NaiveDate, until: NaiveDate) -> Vec<String> {
    let mut out: Vec<String> = named_files(place, since, until).into_iter().map(|f| f.pc).collect();
    out.sort();
    out.dedup();
    out
}

pub struct Item {
    pub record: J,
    pub trail: Vec<J>,
    pub related: Vec<J>,
    pub file: String,
}

/// 番号から1件と、同じ端末の直前の記録・同じ操作のほかの記録
pub fn find(number: &str, place: &Place, today: NaiveDate) -> Result<Option<Item>, String> {
    if number.is_empty() {
        return Ok(None);
    }
    // 番号に月日が入っているので、まずその日のファイルを探す
    let guess = || {
        let b = number.as_bytes();
        let shaped = b.len() >= 7 && b[0].is_ascii_uppercase() && b[1] == b'-' && b[6] == b'-' && b[2..6].iter().all(u8::is_ascii_digit);
        let (m, d) = if shaped { (number[2..4].parse().ok()?, number[4..6].parse().ok()?) } else { return None };
        [today.year(), today.year() - 1].into_iter().filter_map(|y| NaiveDate::from_ymd_opt(y, m, d)).find(|x| *x <= today)
    };
    let ranges = guess().map(|d| (d, d)).into_iter().chain([(today - Days::new(400), today)]);
    for (since, until) in ranges {
        for f in files(place, since, until, "") {
            let rows = read(&f.read)?;
            let hits: Vec<usize> = (0..rows.len()).filter(|i| part(&rows[*i], "ref") == number).collect();
            let Some(main) = hits.iter().copied().min_by_key(|i| (rank(&rows[*i]), *i)) else { continue };
            let pid = part(&rows[main], "pid");
            let trail: Vec<J> = rows[..hits[0]].iter().filter(|x| part(x, "pid") == pid).cloned().collect();
            return Ok(Some(Item {
                record: rows[main].clone(),
                trail: trail[trail.len().saturating_sub(15)..].to_vec(),
                related: hits.iter().filter(|i| **i != main).map(|i| rows[*i].clone()).collect(),
                file: f.shown,
            }));
        }
    }
    Ok(None)
}

// ------------------------------------------------------------------ 出す形
fn brief(r: &J) -> J {
    let v = |k: &str| value(r, k);
    json!({"ref": v("ref"), "at": v("at"), "kind": v("kind"), "kind_label": kind_label(r), "level": v("level"), "pc": v("pc"), "mode": v("mode"), "where": v("where"),
           "path": value(part(r, "request"), "path"), "what": v("what"), "shown": value(part(r, "response"), "message"), "cause": cause(r)})
}

/// なぜなぜ分析シートの下書き
pub fn why_sheet(found: &Item) -> String {
    let r = &found.record;
    let (req, res, chain) = (part(r, "request"), part(r, "response"), chain(r));
    let line = part(r, "line");
    let place = if truthy(req) { format!(" / {} {}", text(req, "method"), text(req, "path")) } else { String::new() };
    let mut lines = vec![
        "なぜなぜ分析シート".into(),
        "=".repeat(40),
        format!("記録番号 : {}", text(r, "ref")),
        format!("発生日時 : {}", text(r, "at")),
        format!("端末     : {}(ログインID {})", text(r, "pc"), text(r, "login")),
        format!("モード   : {} / 担当ライン {} / 版 {}", text(r, "mode"), if truthy(line) { py_text(line) } else { "-".into() }, text(r, "version")),
        format!("どこで   : {}{place}", text(r, "where")),
        String::new(),
        "【事象】(何が起きたか)".into(),
        format!("  {}", text(r, "what")),
    ];
    if truthy(part(res, "message")) {
        lines.push(format!("  画面に出した文言: {}(理由コード {} / {})", text(res, "message"), text(res, "code"), text(res, "status")));
    }
    if let Some(input) = ["body", "args"].map(|k| part(req, k)).into_iter().find(|v| truthy(v)) {
        lines.push(format!("  そのときの入力: {}", dumps(input)));
    }
    for rel in &found.related {
        lines.push(format!("  同じ操作の記録: {} {}({})", py_text(&kind_label(rel)), text(rel, "what"), text(rel, "where")));
    }
    lines.extend(["".into(), "【直前の操作】(同じ端末・同じ起動のあいだ。古い順)".into()]);
    for t in &found.trail[found.trail.len().saturating_sub(10)..] {
        let at: String = text(t, "at").chars().skip(11).take(8).collect();
        let path = part(part(t, "request"), "path");
        let what = text(t, "what");
        lines.push(format!("  {at} {} {} {}", py_text(&kind_label(t)), if truthy(path) { py_text(path) } else { text(t, "where") }, head(&what, 80)));
    }
    if found.trail.is_empty() {
        lines.push("  (記録なし)".into());
    }
    if let Some(state) = part(r, "state").as_object().filter(|o| !o.is_empty()) {
        lines.extend(["".into(), "【その時の状態】".into()]);
        lines.extend(state.iter().map(|(k, v)| format!("  {k}: {}", py_text(v))));
    }
    lines.extend(["".into(), "【原因の連鎖】(外側 → 内側。プログラムが残した事実)".into()]);
    lines.extend(chain.iter().enumerate().map(|(i, c)| format!("  {}. {}: {}  ({})", i + 1, text(c, "type"), text(c, "message"), text(c, "at"))));
    if chain.is_empty() {
        lines.push("  (例外は無し。断った理由・警告の文を事象として扱う)".into());
    }
    let shown = part(res, "message");
    let mut hints = vec![if truthy(shown) { py_text(shown) } else { text(r, "what") }];
    hints.extend(chain.iter().rev().take(4).map(|c| format!("{}: {}", text(c, "type"), text(c, "message"))));
    lines.extend(["".into(), "【なぜなぜ】(候補を確かめて書き直す。わかったところまでで止めない)".into()]);
    for i in 0..5 {
        lines.push(format!("  なぜ{}: {}", i + 1, hints.get(i).map_or("", String::as_str)));
        lines.push("    → 確かめたこと: ".into());
    }
    lines.extend(["", "【真因】", "  ", "", "【対策】(再発防止・誰が・いつまでに)", "  ", "", "【確認】(対策の効果をどう確かめたか)", "  "].map(String::from));
    lines.join("\n") + "\n"
}

/// 一覧の CSV
pub fn to_csv(records: &[J]) -> String {
    let mut rows = vec![["記録番号", "日時", "種類", "端末", "ログインID", "モード", "ライン", "どこで", "経路", "何が", "画面に出した文言", "理由コード", "原因(いちばん内側)", "版"].map(String::from).to_vec()];
    // csv.writer は None を空にする
    let cell = |v: &J| if v.is_null() { String::new() } else { py_text(v) };
    rows.extend(records.iter().map(|r| {
        let (req, res) = (part(r, "request"), part(r, "response"));
        let v = |k: &str| cell(&value(r, k));
        vec![v("ref"), v("at"), cell(&kind_label(r)), v("pc"), v("login"), v("mode"), v("line"), v("where"),
             strip(&format!("{} {}", text(req, "method"), text(req, "path"))).into(), v("what"), cell(&value(res, "message")), cell(&value(res, "code")), cause(r), v("version")]
    }));
    csv_text(&rows)
}

// ------------------------------------------------------------------ 画面の口
/// `?from=&to=&kinds=&pc=&q=&limit=`。`me` は、この端末の名前
pub fn query(args: &J, me: &str, today: NaiveDate) -> Result<Query, String> {
    let given = |k: &str| text(args, k);
    let day = |k: &str, default: NaiveDate| strptime(&given(k), "%Y-%m-%d").map_or(default, |d| d.date());
    let until = day("to", today);
    let since = day("from", until - Days::new(6));
    let asked = given("kinds");
    let mut kinds: Vec<String> = asked.split(',').filter(|k| KINDS.iter().any(|(x, _)| x == k)).map(String::from).collect();
    if kinds.is_empty() {
        kinds = DEFAULT_KINDS.map(String::from).to_vec();
    }
    let pc = strip(&given("pc")).to_string();
    let limit = match given("limit") {
        t if t.is_empty() => 500,
        t => py_int(&t).ok_or_else(|| format!("ValueError: invalid literal for int() with base 10: {}", py_repr(&t.as_str().into())))?,
    };
    Ok(Query {
        since: since.min(until), until: since.max(until), kinds,
        pc: if pc == "@me" { me.into() } else { pc },
        text: head(&given("q"), 200).into(),
        limit: limit.clamp(1, 2000) as usize,
    })
}

pub fn list_view(q: &Query, place: &Place, me: &str) -> Result<J, String> {
    let rows = search(q, place)?;
    let labels: Map<String, J> = KINDS.iter().map(|(k, l)| (k.to_string(), (*l).into())).collect();
    Ok(json!({"root": place.shown.display().to_string(), "exists": place.read.exists(), "from": q.since.to_string(), "to": q.until.to_string(), "me": me,
              "pcs": pcs(place, q.since, q.until), "kinds": labels, "count": rows.len(), "limit": q.limit, "records": rows.iter().map(brief).collect::<Vec<_>>()}))
}

pub fn item_view(found: &Item) -> J {
    let label = KINDS.iter().find(|(k, _)| part(&found.record, "kind") == *k).map_or("", |(_, l)| *l);
    json!({"record": found.record, "trail": found.trail.iter().map(brief).collect::<Vec<_>>(), "related": found.related.iter().map(brief).collect::<Vec<_>>(),
           "file": found.file, "sheet": why_sheet(found), "kind_label": label})
}
