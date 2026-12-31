//! 看板集計(元: `kanban/presenters/stats.py`)。看板履歴の出来事を1回ずつ(出した → 発送 → 届いた)に組み立てて数える

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, TimeDelta};
use serde_json::{json, Map, Value as J};

use super::lines::{display_name, line_info, line_order, table_name_for, COL_MATERIAL, COL_SIZE, LINE_MASTER};
use super::shared::{Fail, Read, SharedDb};
use super::{events, models::parse_datetime};
use crate::pynum::{is_space, py_float, py_int, repr, strip};
use crate::pystr::nfkc;
use crate::sqlite_toolkit::Row;

/// これより短い注文中・発送の無いラインの赤は、押し間違いとして数えない(分)
pub const MISTAKE_MINUTES: i64 = 5;

#[derive(Clone, Debug)]
pub struct Event {
    pub at: NaiveDateTime,
    pub line: String,
    pub mgmt_no: String,
    pub kind: &'static str,
    pub material: String,
    pub size: String,
    pub ordered_at: Option<NaiveDateTime>,
}

#[derive(Clone, Debug)]
pub struct Comment {
    pub at: NaiveDateTime,
    pub line: String,
    pub mgmt_no: String,
    pub side: String,
    pub body: String,
}

/// 1回ぶん
#[derive(Clone, Debug)]
pub struct Cycle {
    pub line: String,
    pub mgmt_no: String,
    pub material: String,
    pub size: String,
    pub ordered_at: NaiveDateTime,
    pub shipped_at: Option<NaiveDateTime>,
    pub delivered_at: Option<NaiveDateTime>,
    pub next_ordered_at: Option<NaiveDateTime>,
    /// 倉庫の端末に初めて出た時刻
    pub seen_at: Option<NaiveDateTime>,
    /// 注文中だった期間(付けた・外した)
    pub holds: Vec<(NaiveDateTime, Option<NaiveDateTime>)>,
}

/// 集計の材料
#[derive(Default)]
pub struct Dataset {
    pub available: bool,
    pub why: String,
    pub events: Vec<Event>,
    /// ライン → いまの看板の枚数
    pub totals: HashMap<String, i64>,
    pub comments: Vec<Comment>,
    /// 看板履歴の行そのまま
    pub history_rows: Vec<Row>,
    pub history_path: String,
}

fn hours(a: Option<NaiveDateTime>, b: Option<NaiveDateTime>) -> Option<f64> {
    let (a, b) = (a?, b?);
    (b >= a).then(|| round1((b - a).num_seconds() as f64 / 3600.0))
}
fn days(a: Option<NaiveDateTime>, b: Option<NaiveDateTime>) -> Option<i64> {
    Some((b?.date() - a?.date()).num_days())
}
/// Python の `round(v, 1)`(半分は偶数の側)
fn round1(v: f64) -> f64 {
    format!("{v:.1}").parse().unwrap_or(v)
}
/// Python(3.12 から)の `sum`。小数の足し算の端数を覚えておいて、最後に足す
pub(super) fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut lost) = (0.0f64, 0.0f64);
    for x in values {
        let t = total + x;
        lost += if total.abs() >= x.abs() { (total - t) + x } else { (x - t) + total };
        total = t;
    }
    if lost != 0.0 && lost.is_finite() { total + lost } else { total }
}

/// サイズ欄から、1回の数量と単位。`"2200 × 50M : 3本"` → `(3.0, "本")`
pub fn parse_quantity(size: &str) -> (Option<f64>, String) {
    let text = nfkc(size);
    let none = (None, String::new());
    let Some((_, right)) = text.split_once(':') else { return none };
    let right = strip(right);
    let digits = |t: &str| t.bytes().take_while(u8::is_ascii_digit).count();
    let mut n = digits(right);
    if n == 0 {
        return none;
    }
    if let Some(tail) = right[n..].strip_prefix('.') {
        if digits(tail) > 0 {
            n += 1 + digits(tail);
        }
    }
    let unit = right[n..].trim_start_matches(is_space);
    if unit.contains('\n') { none } else { (py_float(&right[..n]), unit.into()) }
}

impl Cycle {
    pub fn quantity(&self) -> (Option<f64>, String) {
        parse_quantity(&self.size)
    }
    pub fn hours_to_seen(&self) -> Option<f64> {
        hours(Some(self.ordered_at), self.seen_at)
    }
    pub fn hours_seen_to_ship(&self) -> Option<f64> {
        hours(self.seen_at, self.shipped_at)
    }
    /// 注文中だった日数の合計(外した分だけ)
    pub fn hold_days(&self) -> Option<i64> {
        self.holds.iter().filter_map(|(a, b)| days(Some(*a), *b)).reduce(|a, b| a + b)
    }
    pub fn days_to_ship(&self) -> Option<i64> {
        days(Some(self.ordered_at), self.shipped_at)
    }
    pub fn days_to_deliver(&self) -> Option<i64> {
        days(Some(self.ordered_at), self.delivered_at)
    }
    pub fn days_to_next(&self) -> Option<i64> {
        days(self.delivered_at, self.next_ordered_at)
    }
    fn kanban(&self) -> (&str, &str) {
        (&self.line, &self.mgmt_no)
    }
}

/// 出てきた順のまま、鍵ごとにまとめる
fn grouped<K: Hash + Eq + Clone, V>(items: impl IntoIterator<Item = (K, V)>) -> Vec<(K, Vec<V>)> {
    let mut at: HashMap<K, usize> = HashMap::new();
    let mut out: Vec<(K, Vec<V>)> = Vec::new();
    for (k, v) in items {
        let i = *at.entry(k.clone()).or_insert_with(|| {
            out.push((k, Vec::new()));
            out.len() - 1
        });
        out[i].1.push(v);
    }
    out
}
fn by_kanban<'a>(cycles: &[&'a Cycle]) -> Vec<((&'a str, &'a str), Vec<&'a Cycle>)> {
    grouped(cycles.iter().map(|c| (c.kanban(), *c)))
}

// ------------------------------------------------------------------ 組み立てる
pub fn parse_events(rows: &[Row]) -> Vec<Event> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for r in rows {
        let text = |c: &str| r.get(c).text_or_empty();
        let id = text("ID");
        if !seen.insert(id.clone()) && !id.is_empty() {
            continue;
        }
        let kind = text("出来事");
        let (Some(at), Some(kind)) = (parse_datetime(&text("日時")), events::ALL_KINDS.into_iter().find(|k| *k == kind)) else { continue };
        out.push(Event { at, line: text("ライン"), mgmt_no: text("管理番号"), kind, material: text("資材"), size: text("サイズ"), ordered_at: parse_datetime(&text("出した日時")) });
    }
    out.sort_by_key(|e| e.at);
    out
}

/// 1回は「出した日時」で見分ける。時刻の順につなぐだけだと、端末の時計のずれで回を取り違える
pub fn build_cycles(all: &[Event], mistake_minutes: i64) -> Vec<Cycle> {
    let mut out = Vec::new();
    let mistake = TimeDelta::minutes(mistake_minutes.max(0));
    for ((line, mgmt_no), mut items) in grouped(all.iter().map(|e| ((e.line.as_str(), e.mgmt_no.as_str()), e))) {
        items.sort_by_key(|e| e.at);
        let mut rounds: Vec<(NaiveDateTime, Vec<&Event>)> = Vec::new();
        for e in items {
            // 出した日時の無い記録は、その時点で直近に出した回へ。それも無ければ、この記録から始まる回
            let key = e.ordered_at.or_else(|| if e.kind == events::ORDERED { Some(e.at) } else { rounds.iter().map(|(k, _)| *k).filter(|k| *k <= e.at).max() }).unwrap_or(e.at);
            match rounds.iter_mut().find(|(k, _)| *k == key) {
                Some((_, group)) => group.push(e),
                None => rounds.push((key, vec![e])),
            }
        }
        let mut mine: Vec<Cycle> = rounds.iter().filter_map(|(key, group)| assemble(line, mgmt_no, *key, group, line_ships(line), mistake)).collect();
        mine.sort_by_key(|c| c.ordered_at);
        for i in 1..mine.len() {
            mine[i - 1].next_ordered_at = Some(mine[i].ordered_at);
        }
        out.extend(mine);
    }
    out.sort_by_key(|c| (line_order(&c.line), c.ordered_at));
    out
}

/// そのラインに発送する人がいるか
fn line_ships(line: &str) -> bool {
    line_info(line).is_none_or(|l| l.warehouse_target || !l.shipping_disabled)
}

/// 1回ぶん。押し間違いで取り消した回は None
fn assemble(line: &str, mgmt_no: &str, key: NaiveDateTime, group: &[&Event], ships: bool, mistake: TimeDelta) -> Option<Cycle> {
    let ordered = group.iter().find(|e| e.kind == events::ORDERED);
    let first = ordered.unwrap_or(&group[0]);
    let mut c = Cycle {
        line: line.into(), mgmt_no: mgmt_no.into(), material: first.material.clone(), size: first.size.clone(), ordered_at: key,
        shipped_at: None, delivered_at: None, next_ordered_at: None, seen_at: None, holds: Vec::new(),
    };
    let (mut cancelled, mut hold_from) = (None, None::<NaiveDateTime>);
    for e in group {
        let ends_hold = matches!(e.kind, events::SHIPPED | events::DELIVERED | events::CANCELLED | events::UNHOLD);
        match e.kind {
            events::SHIPPED => c.shipped_at = Some(e.at),
            events::UNSHIPPED => c.shipped_at = None,
            events::DELIVERED => c.delivered_at = Some(e.at),
            events::CANCELLED => cancelled = Some(e.at),
            events::HOLD => hold_from = hold_from.or(Some(e.at)),
            // 倉庫の端末が何台あっても、いちばん早く出た時刻
            events::SEEN => c.seen_at = Some(c.seen_at.map_or(e.at, |t| t.min(e.at))),
            _ => {}
        }
        if ends_hold {
            // すぐ外したものは数えない
            c.holds.extend(hold_from.take().filter(|from| e.at - *from >= mistake).map(|from| (from, Some(e.at))));
        }
    }
    c.holds.extend(hold_from.map(|from| (from, None)));
    if let (Some(at), None) = (cancelled, c.delivered_at) {
        if c.shipped_at.is_none() && (ships || ordered.is_some_and(|o| at - o.at < mistake)) {
            return None;
        }
        // 発送されていた・発送の無いライン = 届いた
        c.delivered_at = Some(at);
    }
    Some(c)
}

// ------------------------------------------------------------------ 期間
pub fn month_key(d: NaiveDate) -> String {
    format!("{:04}-{:02}", d.year(), d.month())
}

pub fn months_between(start: &str, end: &str) -> Vec<String> {
    let number = |t: &str| t.split_once('-').and_then(|(y, m)| Some(y.parse::<i32>().ok()? * 12 + m.parse::<i32>().ok()? - 1)).unwrap_or(0);
    let (a, b) = (number(start), number(end));
    (a.min(b)..=a.max(b)).map(|n| format!("{:04}-{:02}", n.div_euclid(12), n.rem_euclid(12) + 1)).collect()
}

/// 既定の期間: 今月までの `count` か月
pub fn default_months(today: NaiveDate, count: i32) -> (String, String) {
    let n = today.year() * 12 + today.month0() as i32 - (count - 1);
    (format!("{:04}-{:02}", n.div_euclid(12), n.rem_euclid(12) + 1), month_key(today))
}

pub fn parse_month(text: &str) -> Option<String> {
    let (y, m) = strip(text).split_once('-')?;
    let (y, m) = (py_int(y)?, py_int(m)?);
    ((2000..=2100).contains(&y) && (1..=12).contains(&m)).then(|| format!("{y:04}-{m:02}"))
}

fn in_period<'a>(cycles: &'a [Cycle], months: &[String], line: &str) -> Vec<&'a Cycle> {
    cycles.iter().filter(|c| months.contains(&month_key(c.ordered_at.date())) && (line.is_empty() || c.line == line)).collect()
}

// ------------------------------------------------------------------ 集計
fn mean(values: &[i64]) -> Option<f64> {
    (!values.is_empty()).then(|| round1(values.iter().sum::<i64>() as f64 / values.len() as f64))
}
fn mean_f(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| round1(sum(values.iter().copied()) / values.len() as f64))
}
fn joined(parts: impl IntoIterator<Item = J>) -> J {
    let mut out = Map::new();
    for p in parts {
        if let J::Object(o) = p {
            out.extend(o);
        }
    }
    J::Object(out)
}

/// 届くまでの日数。まだ届いていない回は入れない
fn lead_stats(cycles: &[&Cycle]) -> J {
    let d: Vec<i64> = cycles.iter().filter_map(|c| c.days_to_deliver()).collect();
    json!({"delivered": d.len(), "avg_deliver_days": mean(&d), "min_deliver_days": d.iter().min(), "max_deliver_days": d.iter().max()})
}
fn hold_stats(cycles: &[&Cycle]) -> J {
    let periods: Vec<_> = cycles.iter().flat_map(|c| c.holds.iter().map(move |h| (c.kanban(), h))).collect();
    let done: Vec<i64> = periods.iter().filter_map(|(_, (a, b))| days(Some(*a), *b)).collect();
    json!({"holds": periods.len(), "held_kanbans": periods.iter().map(|(k, _)| k).collect::<HashSet<_>>().len(),
           "holds_open": periods.iter().filter(|(_, (_, b))| b.is_none()).count(), "avg_hold_days": mean(&done), "max_hold_days": done.iter().max()})
}
fn warehouse_stats(cycles: &[&Cycle]) -> J {
    let seen: Vec<f64> = cycles.iter().filter_map(|c| c.hours_to_seen()).collect();
    let ship: Vec<f64> = cycles.iter().filter_map(|c| c.hours_seen_to_ship()).collect();
    json!({"avg_seen_hours": mean_f(&seen), "avg_seen_to_ship_hours": mean_f(&ship), "seen_count": seen.len()})
}
fn next_days(cycles: &[&Cycle]) -> Option<f64> {
    mean(&cycles.iter().filter_map(|c| c.days_to_next()).collect::<Vec<_>>())
}
fn still_open(cycles: &[&Cycle]) -> usize {
    cycles.iter().filter(|c| c.delivered_at.is_none()).count()
}

/// ライン × 月の提出率と回数
fn rate_table(cycles: &[&Cycle], totals: &HashMap<String, i64>, months: &[String], lines: &[&str]) -> Map<String, J> {
    let mut found: HashMap<(&str, String), Vec<&Cycle>> = HashMap::new();
    for c in cycles {
        found.entry((&c.line, month_key(c.ordered_at.date()))).or_default().push(c);
    }
    lines.iter().map(|line| {
        let total = totals.get(*line).copied().unwrap_or(0);
        let rows = months.iter().map(|month| {
            let mine = found.get(&(*line, month.clone())).map_or(&[][..], Vec::as_slice);
            let n = mine.iter().map(|c| &c.mgmt_no).collect::<HashSet<_>>().len();
            let rate = (total != 0).then(|| round1(n as f64 / total as f64 * 100.0));
            joined([json!({"month": month, "total": total, "submitted": n, "count": mine.len(), "rate": rate}), lead_stats(mine)])
        }).collect();
        (line.to_string(), J::Array(rows))
    }).collect()
}

fn line_summary(cycles: &[&Cycle], months: &[String], lines: &[&str]) -> Vec<J> {
    let weeks = (months.len() as f64 * 30.44 / 7.0).round_ties_even().max(1.0);
    lines.iter().map(|line| {
        let mine: Vec<&Cycle> = cycles.iter().copied().filter(|c| c.line == *line).collect();
        let n = mine.len() as f64;
        joined([json!({"line": line, "label": display_name(line), "count": mine.len(), "per_month": round1(n / months.len().max(1) as f64), "per_week": round1(n / weeks)}),
                lead_stats(&mine), json!({"avg_next_days": next_days(&mine), "open": still_open(&mine)}), hold_stats(&mine), warehouse_stats(&mine)])
    }).collect()
}

/// 管理番号の並べ方。数を先に(小さい順)、そのあとに文字
#[derive(Clone, Debug, PartialEq)]
struct Natural(Option<f64>, String);
impl Natural {
    fn of(text: &str) -> Self {
        py_float(text).map_or_else(|| Self(None, text.into()), |n| Self(Some(n), String::new()))
    }
}
impl Eq for Natural {}
impl PartialOrd for Natural {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Natural {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self.0, other.0) {
            (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
            (a, b) => a.is_none().cmp(&b.is_none()).then_with(|| self.1.cmp(&other.1)),
        }
    }
}

/// 数の並べ方の鍵(大きい順。無いものは最後)
fn largest_first(v: Option<f64>) -> (bool, Natural) {
    (v.is_none(), Natural(Some(-v.unwrap_or(0.0)), String::new()))
}

fn head(line: &str, mgmt_no: &str, last: &Cycle) -> J {
    json!({"line": line, "label": display_name(line), "mgmt_no": mgmt_no, "material": last.material, "size": last.size})
}
fn sorted<K: Ord>(mut rows: Vec<(K, J)>) -> Vec<J> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.into_iter().map(|(_, r)| r).collect()
}

/// 看板ごとの注文中。回数の多い順
fn per_kanban_holds(cycles: &[&Cycle], now: NaiveDateTime) -> Vec<J> {
    let held: Vec<&Cycle> = cycles.iter().copied().filter(|c| !c.holds.is_empty()).collect();
    sorted(by_kanban(&held).into_iter().map(|((line, no), mine)| {
        let st = hold_stats(&mine);
        let total: i64 = mine.iter().filter_map(|c| c.hold_days()).sum();
        let since = mine.iter().rev().find_map(|c| c.holds.iter().rev().find(|(_, b)| b.is_none())).map(|(a, _)| *a);
        let key = (-st["holds"].as_i64().unwrap_or(0), -total, line_order(line), Natural::of(no));
        let more = json!({"total_hold_days": total, "open_since": since.map_or(String::new(), |t| t.format("%Y/%m/%d").to_string()), "open_days": days(since, Some(now))});
        (key, joined([head(line, no, mine[mine.len() - 1]), st, more]))
    }).collect())
}

/// 整数になる数は整数で、ほかは小数1桁で
fn num(v: Option<f64>) -> J {
    match v {
        None => J::Null,
        Some(v) if v.fract() == 0.0 && v.abs() < 9e18 => json!(v as i64),
        Some(v) => json!(round1(v)),
    }
}

/// 看板ごとの使用量。月あたりの多い順。途中で量を変えても、その回の量で足す
fn per_kanban_usage(cycles: &[&Cycle], months: &[String]) -> Vec<J> {
    sorted(by_kanban(cycles).into_iter().map(|((line, no), mine)| {
        let last = mine[mine.len() - 1];
        let (qty, unit) = last.quantity();
        let amounts: Vec<f64> = mine.iter().filter_map(|c| c.quantity().0).collect();
        let total = (!amounts.is_empty()).then(|| sum(amounts.iter().copied()));
        let per_month = total.map(|t| round1(t / months.len().max(1) as f64));
        let more = json!({"per_order": num(qty), "unit": unit, "count": mine.len(), "total": num(total), "per_month": num(per_month), "unreadable": mine.len() - amounts.len()});
        ((largest_first(per_month), line_order(line), Natural::of(no)), joined([head(line, no, last), more]))
    }).collect())
}

/// 看板ごとの、届くまでの日数。平均の長い順
fn per_kanban_lead(cycles: &[&Cycle]) -> Vec<J> {
    sorted(by_kanban(cycles).into_iter().map(|((line, no), mine)| {
        let lead = lead_stats(&mine);
        let key = (largest_first(lead["avg_deliver_days"].as_f64()), line_order(line), Natural::of(no));
        (key, joined([head(line, no, mine[mine.len() - 1]), json!({"count": mine.len()}), lead, json!({"avg_next_days": next_days(&mine), "open": still_open(&mine)})]))
    }).collect())
}

/// 看板ごとの回数(週か月)。(ライン・番号・資材・サイズ・期間・回数)
fn per_kanban_counts<'a>(cycles: &[&'a Cycle], by_week: bool) -> Vec<(&'a Cycle, String, usize)> {
    let period = |c: &Cycle| {
        let day = c.ordered_at.date();
        if by_week { (day - Days::new(day.weekday().num_days_from_monday().into())).format("%Y/%m/%d").to_string() } else { month_key(day) }
    };
    let names: HashMap<_, &Cycle> = cycles.iter().map(|c| (c.kanban(), *c)).collect();
    let mut rows: Vec<_> = grouped(cycles.iter().map(|c| ((c.kanban(), period(c)), ()))).into_iter().map(|((k, p), n)| (names[&k], p, n.len())).collect();
    rows.sort_by_cached_key(|(c, p, _)| (line_order(&c.line), p.clone(), Natural::of(&c.mgmt_no)));
    rows
}

/// 1回ごとのコメント(前の回が届いたあと 〜 その回が届いたとき)。`cycles` と同じ並び
fn comments_by_cycle(cycles: &[Cycle], comments: &[Comment]) -> Vec<String> {
    let mut out = vec![String::new(); cycles.len()];
    for (key, mut mine) in grouped(cycles.iter().enumerate().map(|(i, c)| (c.kanban(), i))) {
        mine.sort_by_key(|i| cycles[*i].ordered_at);
        let mut start = NaiveDateTime::MIN;
        for i in mine {
            let end = cycles[i].delivered_at.unwrap_or(NaiveDateTime::MAX);
            out[i] = comments.iter().filter(|x| (x.line.as_str(), x.mgmt_no.as_str()) == key && start < x.at && x.at <= end)
                .map(|x| format!("{} {}: {}", x.at.format("%m/%d %H:%M"), x.side, x.body)).collect::<Vec<_>>().join(" / ");
            start = end;
        }
    }
    out
}

// ------------------------------------------------------------------ CSV
/// CSV の種類と、ファイルの名前
pub const CSV_KINDS: [(&str, &str); 9] = [("cycles", "看板集計_明細"), ("weekly", "看板集計_週"), ("monthly", "看板集計_月"), ("rate", "看板集計_提出率"),
    ("lead", "看板集計_届くまでの日数"), ("summary", "看板集計_ライン要約"), ("history", "看板履歴"), ("holds", "看板集計_注文中"), ("usage", "看板集計_使用量")];

pub fn csv_file_name(kind: &str, months: &[String], line: &str) -> String {
    let title = CSV_KINDS.iter().find(|(k, _)| *k == kind).map_or("", |(_, t)| t);
    let tail = if line.is_empty() { String::new() } else { format!("_{}", display_name(line)) };
    format!("{title}_{}_{}{tail}", months.first().map_or("", String::as_str), months.last().map_or("", String::as_str))
}

/// Python の `csv.writer`(行の終わりは CRLF)
pub fn csv_text<T: AsRef<str>>(rows: &[Vec<T>]) -> String {
    let cell = |t: &str| if t.contains([',', '"', '\r', '\n']) { format!("\"{}\"", t.replace('"', "\"\"")) } else { t.into() };
    rows.iter().map(|r| match r.as_slice() {
        [one] if one.as_ref().is_empty() => "\"\"\r\n".into(),
        _ => r.iter().map(|c| cell(c.as_ref())).collect::<Vec<_>>().join(",") + "\r\n",
    }).collect()
}

fn time(d: Option<NaiveDateTime>) -> String {
    d.map_or(String::new(), |t| t.format("%Y/%m/%d %H:%M").to_string())
}
/// 数の書き方(無ければ空)
fn cell(v: &J) -> String {
    match v {
        J::Null => String::new(),
        J::String(t) => t.clone(),
        J::Number(n) if n.is_f64() => repr(n.as_f64().unwrap_or(0.0)),
        other => other.to_string(),
    }
}
fn cells(row: &J, keys: &[&str]) -> Vec<String> {
    keys.iter().map(|k| cell(&row[*k])).collect()
}
fn int(v: Option<i64>) -> String {
    v.map_or(String::new(), |v| v.to_string())
}

/// 看板か出来事があるライン(並び順)
fn known_lines(data: &Dataset) -> Vec<&'static str> {
    LINE_MASTER.iter().map(|l| l.code).filter(|c| data.totals.contains_key(*c) || data.events.iter().any(|e| e.line == *c)).collect()
}

/// CSV の中身。知らない種類なら None
pub fn build_csv(kind: &str, data: &Dataset, months: &[String], line: &str, mistake_minutes: i64) -> Option<String> {
    let known = known_lines(data);
    let lines: Vec<&str> = if line.is_empty() { known } else { vec![line] };
    let all = build_cycles(&data.events, mistake_minutes);
    let cycles = in_period(&all, months, line);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let title = |t: &[&str]| t.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let start = |c: &Cycle| vec![display_name(&c.line).to_string(), c.mgmt_no.clone(), c.material.clone(), c.size.clone()];
    match kind {
        "cycles" => {
            rows.push(title(&["ライン", "管理番号", "資材", "サイズ", "出した日時", "発送日時", "届いた日時", "発送までの日数", "届くまでの日数", "次に出した日時", "次に出すまでの日数", "コメント",
                              "倉庫に出た日時", "倉庫に出るまでの時間", "出てから発送までの時間", "注文中の回数", "注文中の日数", "数量", "単位"]));
            // 期間の外の回も渡す(前の回が届いた日から、この回のコメントが始まる)
            let notes = comments_by_cycle(&all, &data.comments);
            for (c, note) in all.iter().zip(notes).filter(|(c, _)| cycles.iter().any(|x| std::ptr::eq(*x, *c))) {
                let ((qty, unit), hour) = (c.quantity(), |v: Option<f64>| v.map_or(String::new(), repr));
                rows.push([start(c), vec![time(Some(c.ordered_at)), time(c.shipped_at), time(c.delivered_at), int(c.days_to_ship()), int(c.days_to_deliver()),
                    time(c.next_ordered_at), int(c.days_to_next()), note, time(c.seen_at), hour(c.hours_to_seen()), hour(c.hours_seen_to_ship()),
                    c.holds.len().to_string(), int(c.hold_days()), cell(&num(qty)), unit]].concat());
            }
        }
        "weekly" | "monthly" => {
            rows.push(title(&["ライン", "管理番号", "資材", "サイズ", if kind == "weekly" { "週(月曜日)" } else { "月" }, "出した回数"]));
            rows.extend(per_kanban_counts(&cycles, kind == "weekly").into_iter().map(|(c, period, n)| [start(c), vec![period, n.to_string()]].concat()));
        }
        "rate" => {
            rows.push(title(&["ライン", "月", "看板の枚数", "出した看板の枚数", "提出率(%)", "出した回数", "届いた回数", "届くまでの平均日数"]));
            for (code, table) in &rate_table(&cycles, &data.totals, months, &lines) {
                rows.extend(table.as_array().into_iter().flatten().map(|r| [vec![display_name(code).to_string()],
                    cells(r, &["month", "total", "submitted", "rate", "count", "delivered", "avg_deliver_days"])].concat()));
            }
        }
        "lead" => {
            rows.push(title(&["ライン", "管理番号", "資材", "サイズ", "出した回数", "届いた回数", "届くまでの平均日数", "最短日数", "最長日数", "次に出すまでの平均日数", "未着"]));
            rows.extend(per_kanban_lead(&cycles).iter().map(|r| cells(r, &["label", "mgmt_no", "material", "size", "count", "delivered", "avg_deliver_days",
                "min_deliver_days", "max_deliver_days", "avg_next_days", "open"])));
        }
        "summary" => {
            rows.push(title(&["ライン", "看板の枚数", "出した回数", "週平均", "月平均", "届いた回数", "届くまでの平均日数", "最短日数", "最長日数", "次に出すまでの平均日数", "未着",
                              "注文中の回数", "注文中の平均日数", "倉庫に出るまでの平均時間", "出てから発送までの平均時間"]));
            rows.extend(line_summary(&cycles, months, &lines).iter().map(|r| {
                let total = data.totals.get(r["line"].as_str().unwrap_or("")).copied().unwrap_or(0);
                [vec![cell(&r["label"]), total.to_string()], cells(r, &["count", "per_week", "per_month", "delivered", "avg_deliver_days", "min_deliver_days", "max_deliver_days",
                    "avg_next_days", "open", "holds", "avg_hold_days", "avg_seen_hours", "avg_seen_to_ship_hours"])].concat()
            }));
        }
        "holds" => {
            rows.push(title(&["ライン", "管理番号", "資材", "サイズ", "出した日時", "注文中にした日時", "外した日時", "注文中の日数"]));
            let mut periods: Vec<_> = cycles.iter().flat_map(|c| c.holds.iter().map(move |h| (*c, h.0, h.1))).collect();
            periods.sort_by_key(|(c, from, _)| (line_order(&c.line), *from));
            rows.extend(periods.into_iter().map(|(c, from, to)| [start(c), vec![time(Some(c.ordered_at)), time(Some(from)),
                if to.is_none() { "(注文中)".into() } else { time(to) }, int(days(Some(from), to))]].concat()));
        }
        "usage" => {
            // 月ごとの縦に長い形(Excel で並べ替えやすい)
            rows.push(title(&["ライン", "管理番号", "資材", "サイズ", "月", "出した回数", "数量の合計", "単位", "数量の読めない回"]));
            let mut found = grouped(cycles.iter().map(|c| ((c.line.as_str(), c.mgmt_no.as_str(), month_key(c.ordered_at.date())), *c)));
            found.sort_by_cached_key(|((line, no, month), _)| (line_order(line), line.to_string(), Natural::of(no), no.to_string(), month.clone()));
            for ((.., month), mine) in found {
                let (mut total, mut unit, mut bad) = (0.0, mine[0].quantity().1, 0);
                for (qty, u) in mine.iter().map(|c| c.quantity()) {
                    match qty {
                        None => bad += 1,
                        Some(q) => {
                            total += q;
                            unit = if u.is_empty() { unit } else { u };
                        }
                    }
                }
                let n = mine.len();
                let sum = if n > bad { cell(&num(Some(total))) } else { String::new() };
                rows.push([start(mine[n - 1]), vec![month, n.to_string(), sum, unit, bad.to_string()]].concat());
            }
        }
        "history" => {
            // 集計する前の1件ずつ。期間は「日時」の月。古い順(同じ時刻の中は、書かれた順)
            rows.push(title(&["日時", "ライン", "ライン名", "管理番号", "出来事", "資材", "サイズ", "出した日時", "端末", "ID"]));
            let mut found: Vec<(NaiveDateTime, &Row)> = data.history_rows.iter().filter_map(|r| {
                let at = parse_datetime(&r.get("日時").text_or_empty())?;
                (months.contains(&month_key(at.date())) && (line.is_empty() || r.get("ライン").text_or_empty() == line)).then_some((at, r))
            }).collect();
            found.sort_by_key(|(at, _)| *at);
            rows.extend(found.into_iter().map(|(_, r)| {
                let text = |c: &str| if matches!(r.get(c), crate::pynum::Value::Null) { String::new() } else { r.get(c).py_str() };
                let code = r.get("ライン").text_or_empty();
                let name = display_name(&code).to_string();
                [vec![text("日時"), code, name], ["管理番号", "出来事", "資材", "サイズ", "出した日時", "端末", "ID"].map(text).to_vec()].concat()
            }));
        }
        _ => return None,
    }
    Some(csv_text(&rows))
}

// ------------------------------------------------------------------ 画面
/// 「看板集計」に出すもの
pub fn view(data: &Dataset, months: &[String], line: &str, mistake_minutes: i64, now: NaiveDateTime) -> J {
    let all = known_lines(data);
    let lines: Vec<&str> = if line.is_empty() { all.clone() } else { vec![line] };
    let minutes = mistake_minutes.max(0);
    let whole = build_cycles(&data.events, minutes);
    let cycles = in_period(&whole, months, line);
    let since = data.events.iter().map(|e| e.at).min().map_or(String::new(), |t| t.format("%Y/%m/%d").to_string());
    // slot = 色の番号。ラインの並びで決める(絞り込んでも色が変わらない)
    let shown: Vec<J> = all.iter().map(|c| json!({"code": c, "label": display_name(c), "total": data.totals.get(*c).copied().unwrap_or(0), "slot": line_order(c)})).collect();
    json!({
        "available": data.available, "why": data.why, "months": months, "lines": shown, "selected_lines": lines,
        "rates": rate_table(&cycles, &data.totals, months, &lines), "summary": line_summary(&cycles, months, &lines), "overall": lead_stats(&cycles),
        "kanbans": per_kanban_lead(&cycles), "cycle_count": cycles.len(), "recorded_since": since, "holds_overall": hold_stats(&cycles),
        "warehouse": warehouse_stats(&cycles), "hold_kanbans": per_kanban_holds(&cycles, now), "usage": per_kanban_usage(&cycles, months),
        "mistake_minutes": minutes, "history_path": data.history_path,
    })
}

// ------------------------------------------------------------------ 読む
/// 出来事(看板履歴)と、ラインごとの看板の枚数(共有DB)を読む。`Err` は思わぬ失敗
pub fn load(shared: &SharedDb, history: &SharedDb) -> Result<Dataset, String> {
    let mut data = Dataset::default();
    match fill(&mut data, shared, history) {
        Ok(()) => {}
        Err(Fail::Shared(why)) => data.why = why,
        Err(Fail::Crash(why)) => return Err(why),
    }
    Ok(data)
}

fn fill(data: &mut Dataset, shared: &SharedDb, history: &SharedDb) -> Read<()> {
    let stop = |why: &str| Err(Fail::Shared(why.into()));
    let because = |why: &'static str| move |e: Fail| match e {
        Fail::Shared(e) => Fail::Shared(format!("{why}: {e}")),
        other => other,
    };
    if !shared.exists() {
        return stop("共有DBに届きません。「接続先」を確かめてください。");
    }
    let mut names = shared.table_names()?;
    for l in LINE_MASTER.iter().filter(|l| names.contains(&table_name_for(l.code))) {
        let rows = shared.read_table(&table_name_for(l.code)).map_err(because("共有DBを読めませんでした。少しして自動でやり直します"))?;
        let filled = |r: &Row, c: &str| !strip(&r.get(c).text_or_empty()).is_empty();
        data.totals.insert(l.code.into(), rows.iter().filter(|r| filled(r, COL_MATERIAL) && filled(r, COL_SIZE)).count() as i64);
    }
    data.available = true;
    if names.iter().any(|n| n == "看板コメント") {
        let sql = "SELECT [日時] AS at, [ライン] AS line, [管理番号] AS mgmt_no, [書いた側] AS side, [本文] AS body FROM [看板コメント] WHERE [種類] = 'コメント' ORDER BY [日時]";
        let rows = match shared.select(sql, &[]) {
            Err(Fail::Crash(e)) => return Err(Fail::Crash(e)),
            found => found.unwrap_or_default(),
        };
        data.comments = rows.iter().filter_map(|r| {
            let t = |c: &str| r.get(c).text_or_empty();
            Some(Comment { at: parse_datetime(&t("at"))?, line: t("line"), mgmt_no: t("mgmt_no"), side: t("side"), body: t("body") })
        }).collect();
    }
    let mut source = shared;
    // 以前の置き場所(共有DB)の記録を読むのは、看板履歴のファイルが無いと確かめられたときだけ
    if !history.confirmed_missing() {
        names = history.table_names().map_err(because("看板履歴を読めません。少しして自動でやり直します"))?;
        source = history;
    }
    data.history_path.clone_from(&source.path);
    if !names.iter().any(|n| n == "看板履歴") {
        return stop("まだ記録がありません。看板を出す・発送する・届いた(赤を消す)と、その端末が書き戻すときに記録されます。");
    }
    data.history_rows = source.read_table("看板履歴")?;
    data.events = parse_events(&data.history_rows);
    Ok(())
}
