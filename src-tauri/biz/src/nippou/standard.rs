//! 標準作業時間と梱包力の計算(元: `logic/standard_time.py` `services/standard_time.py` の読む所)
//!
//! 共有の `標準作業時間.sqlite3` は読むだけ。書くのは「共有へ保存」と「過去ぶんを入れる」(日報。日6 で移す)

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use nippou_core::date::Date;
use rusqlite::types::ValueRef;
use rusqlite::Connection;

use super::operator::{self, Staff};
use super::store::{raw, shift_key};
use crate::connection::connect_readonly;
use crate::line_names;
use crate::pynum::{format_g, is_space, py_float, strip, sum, Value};
use crate::pystr::squeeze;
use crate::sqlite_toolkit::error_text;

pub const TEAM_UNKNOWN: &str = "不明";
pub const TEAM_ALL: &str = "全班";
pub const MIN_SAMPLES: usize = 3;
const OVERRUN_RATIO: f64 = 1.5;
const OVERRUN_MIN_MINUTES: f64 = 10.0;
pub const SAMPLES: &str = "T_作業実績";
pub const STANDARDS: &str = "T_標準作業時間";

/// 条件と班の鍵(ライン・班・用途コード・包装仕様NO・サイズ)
pub type Key = [String; 5];

/// サイズの書き方を揃える(8.00x1528 → 8×1528)
pub fn normalize_size(text: &str) -> String {
    let raw = strip(text);
    if raw.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = raw.split(['×', 'x', 'X', '＊', '*']).map(|part| {
        let part = strip(part);
        match py_float(part) {
            None => part.into(),
            Some(v) if v.is_finite() => format!("{v:.3}").trim_end_matches('0').trim_end_matches('.').into(),
            Some(v) => crate::pynum::repr(v),
        }
    }).collect();
    parts.join("×")
}

/// 作業者の欄 → 名前(「(応援)」のような添え書きは落とす。重なりは1つに)
pub fn names_of(worker: &str) -> Vec<String> {
    let (mut text, mut rest) = (String::new(), worker);
    while let Some(c) = rest.chars().next() {
        let tail = &rest[c.len_utf8()..];
        let close = if matches!(c, '（' | '(') { tail.find(['）', ')']).filter(|i| !tail[..*i].contains('\n')) } else { None };
        match close {
            Some(i) => rest = &tail[i + tail[i..].chars().next().map_or(1, char::len_utf8)..],
            None => {
                text.push(c);
                rest = tail;
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for name in text.split(|c| is_space(c) || matches!(c, '・' | ',' | '、' | '/')) {
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.into());
        }
    }
    out
}

/// 作業1件
#[derive(Clone, Default)]
pub struct Sample {
    pub report_date: String,
    pub line: String,
    pub shift: String,
    pub page: i64,
    pub row_no: i64,
    pub team: String,
    pub worker: String,
    pub lot_no: String,
    pub purpose_code: String,
    pub purpose_name: String,
    pub spec_no: String,
    pub size: String,
    /// 日報に打ってある寸法
    pub dimension: String,
    pub packages: f64,
    pub sheets: f64,
    pub workers: f64,
    pub work_minutes: f64,
    pub stop_minutes: f64,
    pub break_minutes: f64,
    pub break_range: String,
    pub break_issue: String,
}

impl Sample {
    pub fn break_unknown(&self) -> bool {
        self.break_minutes > 0.0 && self.break_range.is_empty()
    }
    pub fn person_minutes(&self) -> f64 {
        self.work_minutes * self.workers
    }
    pub fn per_package(&self) -> Option<f64> {
        (self.packages > 0.0).then(|| self.person_minutes() / self.packages)
    }
    pub fn per_sheet(&self) -> Option<f64> {
        (self.sheets > 0.0).then(|| self.person_minutes() / self.sheets)
    }
    /// 標準に数えないわけ。数えるなら空
    pub fn excluded_reason(&self) -> String {
        if self.purpose_code.is_empty() {
            "用途コードが空"
        } else if self.spec_no.is_empty() {
            "包装仕様NOが空"
        } else if self.size.is_empty() {
            "サイズが空"
        } else if self.workers <= 0.0 {
            "作業人数が0"
        } else if self.work_minutes <= 0.0 {
            "作業時間が0"
        } else if self.packages <= 0.0 && self.sheets <= 0.0 {
            "梱包数も枚数も0"
        } else if !self.break_issue.is_empty() {
            return format!("休憩の時刻がありえない({})", self.break_issue);
        } else {
            ""
        }.into()
    }
    pub fn usable(&self) -> bool {
        self.excluded_reason().is_empty()
    }
    /// 鍵。`team` は、班のほかに作業者・オペレーター構成でもまとめるため
    pub fn key(&self, team: &str) -> Key {
        [self.line.clone(), team.into(), self.purpose_code.clone(), self.spec_no.clone(), self.size.clone()]
    }
    pub fn date(&self) -> Option<Date> {
        Date::parse(&self.report_date)
    }
}

pub fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (n > 0).then(|| if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// 真ん中・平均・最小・最大
#[derive(Clone, Copy, Default)]
pub struct Stat {
    pub median: Option<f64>,
    pub mean: Option<f64>,
    pub low: Option<f64>,
    pub high: Option<f64>,
}

impl Stat {
    pub fn of(values: impl Iterator<Item = Option<f64>>) -> Self {
        let found: Vec<f64> = values.flatten().collect();
        if found.is_empty() {
            return Self::default();
        }
        Self {
            median: median(found.iter().copied()), mean: Some(sum(found.iter().copied()) / found.len() as f64),
            low: found.iter().copied().reduce(|a, b| if b < a { b } else { a }), high: found.iter().copied().reduce(|a, b| if b > a { b } else { a }),
        }
    }
}

/// 条件1つの標準
#[derive(Clone)]
pub struct Standard {
    pub key: Key,
    pub purpose_name: String,
    pub count: usize,
    pub per_package: Stat,
    pub per_sheet: Stat,
}

impl Standard {
    /// 件数が足りない(仮)
    pub fn provisional(&self) -> bool {
        self.count < MIN_SAMPLES
    }
    pub fn minutes_for(&self, packages: f64, workers: f64) -> Option<f64> {
        estimate(self.per_package.median, packages, workers)
    }
    pub fn minutes_for_sample(&self, s: &Sample) -> Option<f64> {
        self.minutes_for(s.packages, s.workers).or_else(|| estimate(self.per_sheet.median, s.sheets, s.workers))
    }
}

fn estimate(per: Option<f64>, packages: f64, workers: f64) -> Option<f64> {
    per.filter(|_| packages > 0.0 && workers > 0.0).map(|v| v * packages / workers)
}

/// 標準を大きく超えていれば、標準の何倍か
pub fn overrun_ratio(st: Option<&Standard>, s: &Sample) -> Option<f64> {
    let st = st.filter(|st| !st.provisional() && s.usable())?;
    let standard = st.minutes_for_sample(s).filter(|v| *v > 0.0)?;
    (s.work_minutes - standard >= OVERRUN_MIN_MINUTES && s.work_minutes >= standard * OVERRUN_RATIO).then(|| s.work_minutes / standard)
}

/// サイズの並び: 数は数の順、数でない字はそのあと
fn size_order(size: &str) -> Vec<(u8, f64, &str)> {
    size.split('×').map(|p| py_float(p).map_or((1, 0.0, p), |v| (0, v, ""))).collect()
}

fn by_size(a: &str, b: &str) -> Ordering {
    let (a, b) = (size_order(a), size_order(b));
    a.iter().zip(&b).map(|(x, y)| x.0.cmp(&y.0).then(x.1.total_cmp(&y.1)).then(x.2.cmp(y.2))).find(|o| o.is_ne()).unwrap_or(a.len().cmp(&b.len()))
}

/// ライン → 用途 → 仕様 → サイズ → 全班が先 → 班
fn order(a: &Standard, b: &Standard) -> Ordering {
    let ([la, ta, pa, na, sa], [lb, tb, pb, nb, sb]) = (&a.key, &b.key);
    (la, pa, na).cmp(&(lb, pb, nb)).then_with(|| by_size(sa, sb)).then_with(|| (ta != TEAM_ALL, ta).cmp(&(tb != TEAM_ALL, tb)))
}

/// 鍵ごとの作業。はじめに出てきた順
pub struct Groups<'a> {
    at: HashMap<Key, usize>,
    all: Vec<(Key, Vec<&'a Sample>)>,
}

impl<'a> Groups<'a> {
    /// `names` が、その作業を数える班(作業者・オペレーター構成)
    pub fn of(samples: &'a [Sample], names: impl Fn(&Sample) -> Vec<String>) -> Self {
        let mut out = Self { at: HashMap::new(), all: Vec::new() };
        for s in samples {
            for name in names(s) {
                let key = s.key(&name);
                let at = *out.at.entry(key.clone()).or_insert_with(|| {
                    out.all.push((key, Vec::new()));
                    out.all.len() - 1
                });
                out.all[at].1.push(s);
            }
        }
        out
    }
    pub fn get(&self, key: &Key) -> &[&'a Sample] {
        self.at.get(key).map_or(&[], |i| &self.all[*i].1)
    }
}

/// 班と「全班」
pub fn team_names(s: &Sample) -> Vec<String> {
    vec![s.team.clone(), TEAM_ALL.into()]
}

/// いちばん多い用途名(同じ数なら先に出たほう)
fn common_name(rows: &[&Sample]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in rows.iter().map(|s| s.purpose_name.as_str()).filter(|n| !n.is_empty()) {
        match counts.iter_mut().find(|(n, _)| *n == name) {
            Some(c) => c.1 += 1,
            None => counts.push((name, 1)),
        }
    }
    counts.iter().rev().max_by_key(|(_, n)| *n).map_or_else(String::new, |(n, _)| n.to_string())
}

/// 標準に数える作業だけから、鍵ごとの標準を出す
pub fn standards(groups: &Groups) -> Vec<Standard> {
    let mut out: Vec<Standard> = groups.all.iter().filter_map(|(key, rows)| {
        let rows: Vec<&Sample> = rows.iter().copied().filter(|s| s.usable()).collect();
        (!rows.is_empty()).then(|| Standard {
            key: key.clone(), purpose_name: common_name(&rows), count: rows.len(), per_package: Stat::of(rows.iter().map(|s| s.per_package())), per_sheet: Stat::of(rows.iter().map(|s| s.per_sheet())),
        })
    }).collect();
    out.sort_by(order);
    out
}

/// その作業のオペレーター構成
pub fn operator_of(s: &Sample, staff: &Staff) -> (String, operator::Order) {
    let (label, counts) = operator::composition(names_of(&s.worker).iter().map(|n| staff.kind(n)));
    (label, operator::order(counts))
}

/// オペレーター構成ごとの標準を、人数の少ない順に
pub fn operator_standards(groups: &Groups, staff: &Staff) -> Vec<Standard> {
    let orders: HashMap<String, operator::Order> = groups.all.iter().flat_map(|(_, rows)| rows.iter().map(|s| operator_of(s, staff))).collect();
    let mut out = standards(groups);
    out.sort_by(|a, b| {
        let ([la, ta, pa, na, sa], [lb, tb, pb, nb, sb]) = (&a.key, &b.key);
        (la, pa, na).cmp(&(lb, pb, nb)).then_with(|| by_size(sa, sb)).then_with(|| orders.get(ta).cmp(&orders.get(tb)))
    });
    out
}

// ------------------------------------------------------------------ 条件
/// 用途コード・包装仕様NO・サイズの条件
pub struct Criteria {
    pub purpose_codes: Vec<String>,
    pub spec_nos: Vec<String>,
    pub sizes: Vec<String>,
    /// どれか一致(OR)か
    pub any: bool,
}

fn split_values(text: &str, tidy: impl Fn(&str) -> String) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split([',', '、', '，', ';', '；']).map(tidy) {
        if !part.is_empty() && !out.contains(&part) {
            out.push(part);
        }
    }
    out
}

impl Criteria {
    pub fn parse(purpose_code: &str, spec_no: &str, size: &str, join: &str) -> Self {
        Self { purpose_codes: split_values(purpose_code, squeeze), spec_nos: split_values(spec_no, squeeze), sizes: split_values(size, normalize_size), any: join.to_lowercase() == "or" }
    }
    /// 入れてある欄だけ(見出し, 値)
    fn fields(&self) -> impl Iterator<Item = (usize, &'static str, &Vec<String>)> {
        [("用途コード", &self.purpose_codes), ("包装仕様NO", &self.spec_nos), ("サイズ", &self.sizes)].into_iter().enumerate().map(|(i, (l, v))| (i, l, v)).filter(|(_, _, v)| !v.is_empty())
    }
    pub fn empty(&self) -> bool {
        self.fields().next().is_none()
    }
    /// 一部でも入っていれば合う(標準の表の絞り込み)
    pub fn matches(&self, [_, _, purpose, spec, size]: &Key) -> bool {
        let have = [purpose, spec, size].map(|t| t.to_uppercase());
        let mut hits = self.fields().map(|(i, _, values)| values.iter().any(|w| have[i].contains(&w.to_uppercase())));
        self.empty() || if self.any { hits.any(|h| h) } else { hits.all(|h| h) }
    }
    pub fn describe(&self) -> String {
        let parts: Vec<String> = self.fields().map(|(_, label, v)| if v.len() == 1 { format!("{label} {}", v[0]) } else { format!("{label} {} のどれか", v.join("・")) }).collect();
        parts.join(if self.any { " または " } else { " かつ " })
    }
    fn sql(&self, params: &mut Vec<String>) -> Option<String> {
        let parts: Vec<String> = self.fields().map(|(_, label, values)| {
            params.extend(values.iter().map(|v| v.to_uppercase()));
            format!("UPPER(\"{label}\") IN ({})", vec!["?"; values.len()].join(", "))
        }).collect();
        (!parts.is_empty()).then(|| format!("({})", parts.join(if self.any { " OR " } else { " AND " })))
    }
}

// ------------------------------------------------------------------ 共有の DB を読む
/// 共有の標準作業時間。`shown` は画面に出す場所
pub struct Source<'a> {
    pub path: &'a Path,
    pub name: String,
}

/// 読めたもの。読めなければ `warning` に、わけ
#[derive(Default)]
pub struct Readout {
    pub standards: Vec<Standard>,
    pub samples: i64,
    pub excluded: i64,
    pub source: String,
    pub warning: String,
}

#[derive(Default)]
pub struct Works {
    pub samples: Vec<Sample>,
    standards: HashMap<Key, Standard>,
    pub team: String,
    pub source: String,
    pub warning: String,
}

/// 使う作業の範囲
#[derive(Default)]
pub struct Range {
    pub line: String,
    pub team: String,
    pub start: Option<Date>,
    pub end: Option<Date>,
    pub include_excluded: bool,
}

/// その行の、名前で決まる値
fn cells<const N: usize>(row: &rusqlite::Row, at: &[Option<usize>; N]) -> rusqlite::Result<[Value; N]> {
    let mut out = [const { Value::Null }; N];
    for (cell, i) in out.iter_mut().zip(at) {
        if let Some(i) = i {
            *cell = raw(row.get_ref(*i)?);
        }
    }
    Ok(out)
}

fn number(v: &Value) -> rusqlite::Result<f64> {
    match v {
        Value::Int(n) => Ok(*n as f64),
        Value::Float(v) => Ok(*v),
        v if !v.truthy() => Ok(0.0),
        v => py_float(&v.py_str()).ok_or_else(|| rusqlite::Error::InvalidColumnName(format!("数ではありません: {}", v.py_str()))),
    }
}

pub const SAMPLE_COLUMNS: [&str; 20] = ["報告日", "ライン", "直", "ページ", "行番号", "班", "作業者", "LOT", "用途コード", "用途名", "包装仕様NO", "サイズ", "梱包数", "枚数", "作業人数", "作業時間(分)", "停止時間(分)", "休憩(分)", "休憩の時刻", "休憩の確かめ"];
const STANDARD_COLUMNS: [&str; 15] = ["ライン", "班", "用途コード", "包装仕様NO", "サイズ", "用途名", "件数", "標準(人分/梱包)", "平均(人分/梱包)", "最小(人分/梱包)", "最大(人分/梱包)", "標準(人分/枚)", "平均(人分/枚)", "最小(人分/枚)", "最大(人分/枚)"];

fn rows<const N: usize, T>(conn: &Connection, sql: &str, params: &[String], columns: [&str; N], make: impl Fn([Value; N]) -> rusqlite::Result<T>) -> rusqlite::Result<Vec<T>> {
    let mut st = conn.prepare(sql)?;
    let at = columns.map(|name| st.column_index(name).ok());
    let found = st.query_map(rusqlite::params_from_iter(params), |r| make(cells(r, &at)?))?.collect();
    found
}

fn sample(v: [Value; 20]) -> rusqlite::Result<Sample> {
    let (t, n) = (|i: usize| v[i].text_or_empty(), |i: usize| number(&v[i]));
    Ok(Sample {
        report_date: t(0), line: t(1), shift: t(2), page: n(3)? as i64, row_no: n(4)? as i64, team: if v[5].truthy() { t(5) } else { TEAM_UNKNOWN.into() }, worker: t(6), lot_no: t(7), purpose_code: t(8), purpose_name: t(9),
        spec_no: t(10), size: t(11), dimension: String::new(), packages: n(12)?, sheets: n(13)?, workers: n(14)?, work_minutes: n(15)?, stop_minutes: n(16)?, break_minutes: n(17)?, break_range: t(18), break_issue: t(19),
    })
}

fn standard(v: [Value; 15]) -> rusqlite::Result<Standard> {
    let t = |i: usize| v[i].text_or_empty();
    let n = |i: usize| if v[i] == Value::Null { Ok(None) } else { number(&v[i]).map(Some) };
    let stat = |i: usize| Ok::<_, rusqlite::Error>(Stat { median: n(i)?, mean: n(i + 1)?, low: n(i + 2)?, high: n(i + 3)? });
    Ok(Standard { key: [t(0), t(1), t(2), t(3), t(4)], purpose_name: t(5), count: number(&v[6])? as usize, per_package: stat(7)?, per_sheet: stat(11)? })
}

/// いま溜まっている、そのラインの作業ぜんぶ(数えないものも)
pub fn line_samples(conn: &Connection, line: &str) -> rusqlite::Result<Vec<Sample>> {
    rows(conn, &format!("SELECT * FROM \"{SAMPLES}\" WHERE ライン=?"), &[line.to_string()], SAMPLE_COLUMNS, sample)
}

/// 作業者の欄 → 班。名簿で引いて、いちばん多い班(同数なら「混成」)
pub fn team_of(worker: &str, roster: &HashMap<String, String>) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for team in names_of(worker).iter().filter_map(|n| roster.get(n)).filter(|t| !t.is_empty()) {
        match counts.iter_mut().find(|(t, _)| t == team) {
            Some(c) => c.1 += 1,
            None => counts.push((team, 1)),
        }
    }
    let most = counts.iter().map(|c| c.1).max();
    match counts.iter().filter(|c| Some(c.1) == most).collect::<Vec<_>>()[..] {
        [] => TEAM_UNKNOWN,
        [(team, _)] => team,
        _ => "混成",
    }.into()
}

fn has(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?", [table], |r| r.get::<_, i64>(0)).map(|n| n > 0)
}

impl Source<'_> {
    fn missing(&self) -> String {
        format!("{} はまだありません(共有へ保存すると作られます)", self.name)
    }
    fn whole(&self) -> String {
        format!("共有の {}(全端末)", self.name)
    }
    fn no_table(&self) -> String {
        format!("{}(まだ表がありません)", self.name)
    }
    /// 読む。`Err` は画面に出す知らせ
    fn with<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let conn = connect_readonly(self.path, Duration::from_secs(5)).map_err(|e| format!("{} を開けません: {e}", self.name))?;
        work(&conn).map_err(|e| format!("{} を読めませんでした: {}", self.name, error_text(&e)))
    }

    /// いまの標準ぜんぶ
    pub fn read(&self) -> Readout {
        if !self.path.exists() {
            return Readout { source: self.missing(), ..Readout::default() };
        }
        let found = self.with(|conn| {
            if !has(conn, STANDARDS)? {
                return Ok(None);
            }
            let found = rows(conn, &format!("SELECT * FROM \"{STANDARDS}\""), &[], STANDARD_COLUMNS, standard)?;
            let counts = if has(conn, SAMPLES)? {
                conn.query_row(&format!("SELECT COALESCE(SUM(標準に数える), 0), COALESCE(SUM(1 - 標準に数える), 0) FROM \"{SAMPLES}\""), [], |r| Ok((count(r.get_ref(0)?), count(r.get_ref(1)?))))?
            } else {
                (0, 0)
            };
            Ok(Some((found, counts)))
        });
        match found {
            Err(warning) => Readout { warning, ..Readout::default() },
            Ok(None) => Readout { source: self.no_table(), ..Readout::default() },
            Ok(Some((mut standards, (samples, excluded)))) => {
                standards.sort_by(order);
                Readout { standards, samples, excluded, source: self.whole(), warning: String::new() }
            }
        }
    }

    /// 標準に数える作業。読めなければ空(知らせは `read` が出す)
    pub fn usable(&self, line: &str) -> Vec<Sample> {
        if !self.path.exists() {
            return Vec::new();
        }
        let (more, params) = if line.is_empty() { ("", vec![]) } else { (" AND ライン=?", vec![line.to_string()]) };
        self.with(|conn| rows(conn, &format!("SELECT * FROM \"{SAMPLES}\" WHERE 標準に数える=1{more}"), &params, SAMPLE_COLUMNS, sample)).unwrap_or_default()
    }

    /// 条件に合う作業と、比べる標準
    pub fn works(&self, criteria: &Criteria, range: &Range) -> Works {
        let any_team = range.team.is_empty() || range.team == TEAM_ALL;
        let team = if any_team { TEAM_ALL.to_string() } else { range.team.clone() };
        if !self.path.exists() {
            return Works { team, source: self.missing(), ..Works::default() };
        }
        let (mut wanted, mut params) = (vec!["1=1".to_string()], Vec::new());
        if !range.line.is_empty() {
            wanted.push("ライン=?".into());
            params.push(range.line.clone());
        }
        if !any_team {
            wanted.push("班=?".into());
            params.push(team.clone());
        }
        if !range.include_excluded {
            wanted.push("標準に数える=1".into());
        }
        wanted.extend(criteria.sql(&mut params));
        let found = self.with(|conn| {
            if !has(conn, SAMPLES)? {
                return Ok(None);
            }
            let samples = rows(conn, &format!("SELECT * FROM \"{SAMPLES}\" WHERE {}", wanted.join(" AND ")), &params, SAMPLE_COLUMNS, sample)?;
            let mut lines: Vec<String> = samples.iter().map(|s| s.line.clone()).collect();
            lines.sort();
            lines.dedup();
            let mut standards = Vec::new();
            if !lines.is_empty() && has(conn, STANDARDS)? {
                let sql = format!("SELECT * FROM \"{STANDARDS}\" WHERE 班=? AND ライン IN ({})", vec!["?"; lines.len()].join(", "));
                lines.insert(0, team.clone());
                standards = rows(conn, &sql, &lines, STANDARD_COLUMNS, standard)?;
            }
            Ok(Some((samples, standards)))
        });
        let (mut samples, standards) = match found {
            Err(warning) => return Works { team, warning, ..Works::default() },
            Ok(None) => return Works { team, source: self.no_table(), ..Works::default() },
            Ok(Some(found)) => found,
        };
        if range.start.is_some() || range.end.is_some() {
            samples.retain(|s| s.date().is_some_and(|d| range.start.is_none_or(|a| a <= d) && range.end.is_none_or(|b| d <= b)));
        }
        samples.sort_by(|a, b| (a.date(), shift_key(&a.shift), a.page, a.row_no, &a.line).cmp(&(b.date(), shift_key(&b.shift), b.page, b.row_no, &b.line)));
        Works { samples, standards: standards.into_iter().map(|st| (st.key.clone(), st)).collect(), team, source: self.whole(), warning: String::new() }
    }
}

fn count(v: ValueRef) -> i64 {
    match v {
        ValueRef::Integer(n) => n,
        ValueRef::Real(v) => v as i64,
        _ => 0,
    }
}

impl Works {
    /// その作業と同じ条件の標準
    pub fn standard_for(&self, s: &Sample) -> Option<&Standard> {
        self.standards.get(&s.key(&self.team))
    }
}

// ------------------------------------------------------------------ 式の文
fn n(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 { format_g(v, 6) } else { format!("{v:.1}") }
}

pub fn per_package_formula(s: &Sample) -> String {
    s.per_package().map_or("梱包数が0なので出せません".into(), |v| format!("{}分 × {}人 ÷ {}梱包 = {v:.1} 人分/梱包", n(s.work_minutes), n(s.workers), n(s.packages)))
}

pub fn per_sheet_formula(s: &Sample) -> String {
    s.per_sheet().map_or("枚数が0なので出せません".into(), |v| format!("{}分 × {}人 ÷ {}枚 = {v:.1} 人分/枚", n(s.work_minutes), n(s.workers), n(s.sheets)))
}

pub fn standard_minutes_formula(st: Option<&Standard>, s: &Sample) -> String {
    let Some(st) = st else { return "比べる標準がありません".into() };
    if !s.usable() {
        return format!("標準に数えない作業です({})", s.excluded_reason());
    }
    for (value, amount, unit, more) in [(st.per_package.median, s.packages, "梱包", ""), (st.per_sheet.median, s.sheets, "枚", "(梱包数が無いので枚あたり)")] {
        if let (Some(v), Some(found)) = (value, estimate(value, amount, s.workers)) {
            return format!("標準 {v:.1}人分/{unit} × {}{unit} ÷ {}人 = {found:.1}分{more}", n(amount), n(s.workers));
        }
    }
    "標準の値が無いので出せません".into()
}

pub fn diff_formula(s: &Sample, standard: Option<f64>) -> String {
    standard.map_or_else(String::new, |v| format!("{}分 − {v:.1}分 = {:+.1}分", n(s.work_minutes), s.work_minutes - v))
}

pub fn median_formula(values: &[f64], unit: &str) -> String {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let (len, mid) = (v.len(), v.len() / 2);
    match len {
        0 => String::new(),
        _ if len % 2 == 1 => format!("{len}件を小さい順に並べた{}件目 = {:.1} {unit}", mid + 1, v[mid]),
        _ => format!("{len}件を小さい順に並べた{mid}件目と{}件目の平均 = ({:.1} + {:.1}) ÷ 2 = {:.1} {unit}", mid + 1, v[mid - 1], v[mid], (v[mid - 1] + v[mid]) / 2.0),
    }
}

pub fn mean_formula(values: &[f64], unit: &str) -> String {
    if values.is_empty() {
        return String::new();
    }
    let total = sum(values.iter().copied());
    format!("合計 {total:.1} ÷ {}件 = {:.1} {unit}", values.len(), total / values.len() as f64)
}

pub fn estimate_formula(per: Option<f64>, packages: f64, workers: f64) -> String {
    match (per, estimate(per, packages, workers)) {
        (Some(v), Some(found)) => format!("標準 {v:.1}人分/梱包 × {}梱包 ÷ {}人 = {found:.1}分", n(packages), n(workers)),
        _ => String::new(),
    }
}

// ------------------------------------------------------------------ 梱包力
pub const POWER_BASE: f64 = 100.0;
/// まとめ方と、その見出し
pub const POWER_GROUPS: [(&str, &str); 6] = [("team", "班"), ("operator", "オペレーター構成"), ("worker", "作業者"), ("shift", "直"), ("date", "日"), ("line", "ライン")];

/// 標準どおりなら何人分かかるか。比べられなければ `None`
pub fn standard_person_minutes(st: Option<&Standard>, s: &Sample) -> Option<f64> {
    let st = st.filter(|st| !st.provisional() && s.usable())?;
    let by = |per: Option<f64>, amount: f64| per.filter(|_| amount > 0.0).map(|v| v * amount);
    by(st.per_package.median, s.packages).or_else(|| by(st.per_sheet.median, s.sheets))
}

/// まとめ1つの梱包力
#[derive(Clone, Default)]
pub struct Power {
    pub label: String,
    pub works: usize,
    pub compared: usize,
    pub standard_pm: f64,
    pub actual_pm: f64,
    pub packages: f64,
    /// 日と直の並び(日, 直の順番, 直)
    pub order: (String, usize, String),
}

impl Power {
    pub fn new(label: &str) -> Self {
        Self { label: label.into(), ..Self::default() }
    }
    pub fn add(&mut self, s: &Sample, standard: Option<f64>) {
        self.works += 1;
        let Some(standard) = standard else { return };
        self.compared += 1;
        self.standard_pm += standard;
        self.actual_pm += s.person_minutes();
        self.packages += s.packages;
    }
    pub fn power(&self) -> Option<f64> {
        (self.compared > 0 && self.actual_pm > 0.0).then(|| self.standard_pm / self.actual_pm * POWER_BASE)
    }
    pub fn packages_per_person_hour(&self) -> Option<f64> {
        (self.actual_pm > 0.0).then(|| self.packages / (self.actual_pm / 60.0))
    }
    pub fn formula(&self) -> String {
        self.power().map_or("標準と比べられる作業がありません".into(), |p| format!("標準 {:.0}人分 ÷ 実際 {:.0}人分 × 100 = {p:.0}", self.standard_pm, self.actual_pm))
    }
}

pub fn power_meaning(power: Option<f64>) -> String {
    let Some(ratio) = power.map(|p| p / POWER_BASE) else { return String::new() };
    if (ratio - 1.0).abs() < 0.005 {
        "標準どおりの速さ".into()
    } else if ratio > 1.0 {
        format!("標準の{ratio:.2}倍の速さ")
    } else {
        format!("標準の{ratio:.2}倍(標準より遅め)")
    }
}

/// 「大きく超過」の決まり
pub fn overrun_rule() -> String {
    format!("標準作業時間の{OVERRUN_RATIO}倍以上、かつ{OVERRUN_MIN_MINUTES}分以上長い作業(標準が「仮」= {MIN_SAMPLES}件未満の条件は除く)")
}

/// 日か直でまとめるか(並びが時間の順になる)
pub fn is_timeline(group: &str) -> bool {
    matches!(group, "shift" | "date")
}

type Label = (String, (String, usize, String));

fn power_labels(s: &Sample, group: &str, staff: &Staff) -> Vec<Label> {
    let plain = |label: String| vec![(label, Default::default())];
    match group {
        "operator" => plain(operator_of(s, staff).0),
        "worker" => {
            let names = names_of(&s.worker);
            if names.is_empty() { plain(TEAM_UNKNOWN.into()) } else { names.into_iter().map(|n| (n, Default::default())).collect() }
        }
        "shift" | "date" => {
            let when = s.date().map_or_else(|| s.report_date.clone(), |d| d.iso());
            if group == "date" {
                return vec![(s.report_date.clone(), (when, 0, String::new()))];
            }
            vec![(format!("{} {}", s.report_date, s.shift), (when, shift_key(&s.shift).0, s.shift.clone()))]
        }
        "line" => plain(line_names::label(&s.line, "")),
        _ => plain(if s.team.is_empty() { TEAM_UNKNOWN.into() } else { s.team.clone() }),
    }
}

/// 全体と、まとめごと
pub fn packing_power<'a>(samples: impl Iterator<Item = &'a Sample>, standard: impl Fn(&Sample) -> Option<f64>, group: &str, staff: &Staff) -> (Power, Vec<Power>) {
    let (mut total, mut out, mut at) = (Power::new("全体"), Vec::<Power>::new(), HashMap::<String, usize>::new());
    for s in samples.filter(|s| s.usable()) {
        let spm = standard(s);
        total.add(s, spm);
        for (label, order) in power_labels(s, group, staff) {
            let i = *at.entry(label.clone()).or_insert_with(|| {
                out.push(Power { order, ..Power::new(&label) });
                out.len() - 1
            });
            out[i].add(s, spm);
        }
    }
    if is_timeline(group) {
        out.sort_by(|a, b| a.order.cmp(&b.order));
    } else {
        let p = |x: &Power| (x.power().is_none(), -x.power().unwrap_or(0.0));
        out.sort_by(|a, b| p(a).0.cmp(&p(b).0).then(p(a).1.total_cmp(&p(b).1)).then_with(|| a.label.cmp(&b.label)));
    }
    (total, out)
}
