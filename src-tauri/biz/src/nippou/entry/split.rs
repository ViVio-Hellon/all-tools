//! 時間の自動割り振り(元: `logic/time_split.py`)
//!
//! 停止の分をその行に足し、残りを行の重み(梱包数・EX・段取り・VC交換)で分け、5分刻みの時刻に寄せる

use std::collections::{BTreeSet, HashSet};

use serde_json::{json, Value as J};

use super::dec::{Dec, To};
use super::times::{hhmm, stop_minutes};
use super::{get, number, trim, Fields, DAY, STOPS};
use crate::nippou::rest::{is_rest, parse, Range};
use crate::pynum::strip;
use crate::pystr::nfkc;

pub const STEP: i64 = 5;
const FILLED: [&str; 19] = ["LOT", "ZAI", "SIZ", "KEN", "HIT", "MAI", "TUT", "CON", "WEI", "S", "TH", "SS", "THS", "STH", "THT", "S4", "TH4", "S5", "TH5"];
/// 決まった休憩(直・始まり・終わり)
const BREAKS: [(&str, &str, &str); 3] = [("1直", "12:00", "13:00"), ("2直", "18:00", "19:00"), ("3直", "02:00", "03:00")];

/// 枠(始まりからの分・長さ)
pub type Window = (i64, i64);

pub fn is_filled(values: &Fields) -> bool {
    FILLED.iter().any(|f| !trim(values, f).is_empty())
}

pub fn rest_minutes(values: &Fields) -> Dec {
    STOPS.iter().filter(|(code, _)| is_rest(get(values, code))).map(|(_, m)| stop_minutes(get(values, m))).collect::<Vec<_>>().iter().sum()
}

/// まだ何も打っていない停止の欄
pub fn free_slot(values: &Fields) -> Option<(&'static str, &'static str)> {
    STOPS.into_iter().find(|(code, m)| trim(values, code).is_empty() && trim(values, m).is_empty())
}

/// 入れる決まった休憩
#[derive(Clone)]
pub struct BreakSlot {
    pub begin: &'static str,
    pub end: &'static str,
    pub at: i64,
    pub length: i64,
    /// 打ってある休憩(`typed_rests` の番号)
    pub present: Vec<usize>,
}

impl BreakSlot {
    pub fn added(&self) -> bool {
        self.present.is_empty()
    }
    pub fn text(&self) -> String {
        format!("{}〜{}", self.begin, self.end)
    }
}

fn minute(text: &str) -> i64 {
    hhmm(text).unwrap_or(0)
}

/// その範囲に入る決まった休憩(早い順)
pub fn break_slots(start: i64, total: i64, from_start: bool) -> Vec<BreakSlot> {
    let mut out: Vec<BreakSlot> = BREAKS.iter().filter_map(|(_, begin, end)| {
        let (at, length) = ((minute(begin) - start).rem_euclid(DAY), (minute(end) - minute(begin)).rem_euclid(DAY));
        (!(at <= 0 && !from_start || at + length >= total)).then_some(BreakSlot { begin, end, at, length, present: Vec::new() })
    }).collect();
    out.sort_by_key(|s| s.at);
    out
}

/// 打ってある休憩
pub struct TypedRest {
    pub index: usize,
    pub minutes: Dec,
    pub clock: Option<Range>,
    pub slot: &'static str,
}

fn typed_rests(rows: &[Fields], window: Option<(i64, i64)>) -> Vec<TypedRest> {
    let mut out = Vec::new();
    for (index, values) in rows.iter().enumerate() {
        let minutes = rest_minutes(values);
        if !minutes.positive() {
            continue;
        }
        match parse(get(values, "break_range")) {
            Some(ranges) if !ranges.is_empty() && ranges.iter().all(|r| window.is_none_or(|w| r.inside(w))) => {
                out.extend(ranges.into_iter().map(|r| TypedRest { index, minutes: Dec::from(r.minutes()), clock: Some(r), slot: "" }));
            }
            _ => out.push(TypedRest { index, minutes, clock: None, slot: "" }),
        }
    }
    out
}

/// 打ってある休憩が、決まった休憩のどれにあたるか
fn match_rests(rests: &mut [TypedRest], slots: &[BreakSlot], shift_start: i64) {
    let offset = |m: i64| (m - shift_start).rem_euclid(DAY);
    let enough = |r: &TypedRest, s: &BreakSlot| &r.minutes + &r.minutes >= Dec::from(s.length);
    if slots.is_empty() {
        return;
    }
    for rest in rests.iter_mut() {
        let Some(clock) = rest.clock else { continue };
        if let Some(hit) = slots.iter().find(|s| clock.overlaps(Range::new(minute(s.begin), minute(s.end)))) {
            rest.slot = hit.begin;
            continue;
        }
        let r0 = offset(clock.start());
        let r1 = r0 + clock.minutes();
        let near = slots.iter().min_by_key(|s| {
            let s0 = offset(minute(s.begin));
            ((s0 - r1).max(r0 - (s0 + s.length)).max(0), s0)
        });
        if let Some(near) = near.filter(|s| enough(rest, s)) {
            rest.slot = near.begin;
        }
    }
    let mut taken: HashSet<&str> = rests.iter().map(|r| r.slot).filter(|s| !s.is_empty()).collect();
    for rest in rests.iter_mut().filter(|r| r.clock.is_none()) {
        if let Some(free) = slots.iter().find(|s| !taken.contains(s.begin) && enough(rest, s)) {
            rest.slot = free.begin;
            taken.insert(free.begin);
        }
    }
}

/// 動かさない休憩(選んだ行の番号・始まり・終わり・`rests` の番号)
pub type Pin = (usize, i64, i64, usize);

pub struct BreakPlan {
    pub slots: Vec<BreakSlot>,
    pub skip: Vec<Window>,
    pub pins: Vec<Pin>,
    pub rests: Vec<TypedRest>,
}

/// 直と、割り振る範囲
pub struct Span {
    pub shift_start: i64,
    pub shift_total: i64,
    pub start: i64,
    pub total: i64,
    pub from_start: bool,
    pub window: Option<(i64, i64)>,
}

pub fn plan_breaks(rows: &[Fields], chosen: &[usize], span: &Span) -> BreakPlan {
    let mut rests = typed_rests(rows, span.window);
    match_rests(&mut rests, &break_slots(span.shift_start, span.shift_total, true), span.shift_start);
    let mut slots = break_slots(span.start, span.total, span.from_start);
    for s in &mut slots {
        s.present = (0..rests.len()).filter(|i| rests[*i].slot == s.begin).collect();
    }
    let pins = rests.iter().enumerate().filter_map(|(i, rest)| {
        let (clock, at) = (rest.clock?, chosen.iter().rposition(|c| *c == rest.index)?);
        let w0 = (clock.start() - span.start).rem_euclid(DAY);
        Some((at, w0, w0 + clock.minutes(), i))
    }).collect();
    BreakPlan { skip: slots.iter().filter(|s| s.added()).map(|s| (s.at, s.length)).collect(), slots, pins, rests }
}

fn whole(text: &str) -> i64 {
    number(text).unwrap_or(0.0) as i64
}

/// その行の梱包数
pub fn row_packs(values: &Fields) -> Dec {
    let tut = trim(values, "TUT");
    Dec::from((whole(trim(values, "MAI")) * if tut.is_empty() { 1 } else { whole(tut) }).max(0))
}

/// 梱包数を重みに。無い行は平均。1つも無ければ均等で、false
pub fn pack_weights(packs: &[Dec]) -> (Vec<Dec>, bool) {
    let given: Vec<&Dec> = packs.iter().filter(|p| p.positive()).collect();
    if given.is_empty() {
        return (vec![Dec::from(1); packs.len()], false);
    }
    let average = &given.iter().copied().sum::<Dec>() / &Dec::from(given.len() as i64);
    (packs.iter().map(|p| if p.positive() { p.clone() } else { average.clone() }).collect(), true)
}

pub fn weight_note(weighted: bool) -> &'static str {
    if weighted { "梱包数に合わせて割り振ります(梱包数が無い行は平均で数えます)" } else { "梱包数が無いので均等に割り振ります" }
}

/// EX・段取り・VC交換の倍率
pub struct Factors {
    pub ex: Dec,
    pub setup: Dec,
    pub vc: Dec,
}

/// 1〜5 の倍率(小数2桁)。読めなければ `None`
pub fn parse_factor(value: &J) -> Option<Dec> {
    let text = match value {
        J::Null => return None,
        J::String(s) => s.clone(),
        J::Bool(_) => return None,
        other => crate::pyjson::py_str(other),
    };
    let folded = nfkc(&text).replace('_', "");
    let got = Dec::parse(strip(&folded))?;
    (got >= Dec::from(1) && got <= Dec::from(5)).then(|| got.cents())
}

impl Factors {
    pub fn read(raw: &J) -> Self {
        let one = |name: &str, plain: &str| parse_factor(&raw[name]).unwrap_or_else(|| Dec::parse(plain).expect("数"));
        Self { ex: one("ex", "1.2"), setup: one("setup", "1.5"), vc: one("vc", "1.5") }
    }
    pub fn json(&self) -> J {
        json!({"ex": self.ex.float(), "setup": self.setup.float(), "vc": self.vc.float()})
    }
}

fn norm(text: &str) -> String {
    strip(&nfkc(text)).to_uppercase()
}

pub fn is_ex(values: &Fields) -> bool {
    norm(get(values, "ET")).contains("EX")
}

#[derive(Default)]
pub struct RowKind {
    pub lot: String,
    pub ex: bool,
    pub change: bool,
    pub vc_change: bool,
}

/// 行ごとの、ロットの変わり目・VC の変わり目・EX。`before` は、前の直の終わりのロットと VC
pub fn lot_runs(rows: &[Fields], before: Option<(&str, &str)>) -> Vec<RowKind> {
    let (mut lot, mut vc) = before.map_or_else(Default::default, |(l, v)| (norm(l), norm(v)));
    let known = before.is_some() && !lot.is_empty();
    let mut kinds: Vec<RowKind> = Vec::new();
    for (index, values) in rows.iter().enumerate() {
        let (mine, my_vc) = (norm(get(values, "LOT")), norm(get(values, "VC")));
        let mut kind = RowKind::default();
        if !mine.is_empty() && (mine != lot || (index == 0 && !known)) {
            kind.change = true;
            kind.vc_change = !my_vc.is_empty() && !vc.is_empty() && my_vc != vc;
            (lot, vc) = (mine, my_vc);
        } else if !my_vc.is_empty() {
            vc = my_vc;
        }
        kind.lot = lot.clone();
        kinds.push(kind);
    }
    let marked: HashSet<String> = kinds.iter().zip(rows).filter(|(k, v)| !k.lot.is_empty() && is_ex(v)).map(|(k, _)| k.lot.clone()).collect();
    for (kind, values) in kinds.iter_mut().zip(rows) {
        kind.ex = if kind.lot.is_empty() { is_ex(values) } else { marked.contains(&kind.lot) };
    }
    kinds
}

fn pack_count(values: &Fields) -> i64 {
    number(trim(values, "TUT")).map_or(1, |v| v as i64).max(1)
}

/// 段取り・VC交換にあたる停止の記号
#[derive(Default)]
pub struct StopKinds {
    setup: HashSet<String>,
    vc: HashSet<String>,
    setup_labels: Vec<String>,
    vc_labels: Vec<String>,
}

impl StopKinds {
    /// 画面に出す、どの停止を段取り・VC交換と見たか
    pub fn json(&self) -> J {
        json!({"setup_labels": self.setup_labels, "vc_labels": self.vc_labels})
    }
}

/// 停止内訳(記号・名前)から選ぶ
pub fn stop_kinds<'a>(reasons: impl IntoIterator<Item = (&'a str, &'a str)>) -> StopKinds {
    let mut out = StopKinds::default();
    for (code, label) in reasons {
        let (code, label) = (strip(code), strip(label));
        let text = nfkc(label).to_uppercase();
        let (codes, labels) = if text.contains("VC") && text.contains("交換") {
            (&mut out.vc, &mut out.vc_labels)
        } else if text.contains("段取") && !text.contains("変更") {
            (&mut out.setup, &mut out.setup_labels)
        } else {
            continue;
        };
        if !code.is_empty() {
            codes.insert(norm(code));
            labels.push(format!("{code} {label}"));
        }
    }
    out
}

fn has_stop(values: &Fields, codes: &HashSet<String>) -> bool {
    STOPS.iter().any(|(code, _)| codes.contains(&norm(get(values, code))))
}

/// 重みに、EX・段取り・VC交換のぶんを掛ける。画面に出す説明も返す
pub fn adjust_weights(weights: &[Dec], rows: &[Fields], kinds: &[RowKind], factors: &Factors, stops: &StopKinds) -> (Vec<Dec>, Vec<String>) {
    let one = Dec::from(1);
    let (mut out, mut ex_rows, mut changes, mut vc_changes, mut setup_skipped, mut vc_skipped) = (Vec::new(), 0, 0, 0, 0, 0);
    for ((weight, values), kind) in weights.iter().zip(rows).zip(kinds) {
        let mut w = weight * if kind.ex { &factors.ex } else { &one };
        let mut extra = Dec::from(0);
        if kind.change {
            if has_stop(values, &stops.setup) {
                setup_skipped += 1;
            } else {
                extra = &extra + &(&factors.setup - &one);
                changes += 1;
            }
        }
        if kind.vc_change {
            if has_stop(values, &stops.vc) {
                vc_skipped += 1;
            } else {
                extra = &extra + &(&factors.vc - &one);
                vc_changes += 1;
            }
        }
        if extra.positive() {
            w = &w + &(&(&w / &Dec::from(pack_count(values))) * &extra);
        }
        ex_rows += i32::from(kind.ex && factors.ex != one);
        out.push(w);
    }
    let times = |v: &Dec| v.plain().fixed();
    let mut notes = Vec::new();
    if ex_rows > 0 {
        notes.push(format!("EX のロットの {ex_rows} 行は {}倍で数えます", times(&factors.ex)));
    }
    if changes > 0 && factors.setup != one {
        notes.push(format!("ロットの変わり目 {changes} か所の1梱包目は段取りのぶん長め({}倍)", times(&factors.setup)));
    }
    if vc_changes > 0 && factors.vc != one {
        notes.push(format!("VC が前のロットと違う {vc_changes} か所の1梱包目は、VC交換のぶんさらに長め(+{}倍)", times(&(&factors.vc - &one))));
    }
    if setup_skipped > 0 {
        notes.push(format!("段取りの停止({})がある {setup_skipped} か所は、段取りのぶんを足しません(停止の分として渡します)", stops.setup_labels.join("・")));
    }
    if vc_skipped > 0 {
        notes.push(format!("VC交換の停止({})がある {vc_skipped} か所は、VC交換のぶんを足しません(停止の分として渡します)", stops.vc_labels.join("・")));
    }
    (out, notes)
}

/// 始まりからの分 → 時・分
pub fn clock(start: i64, offset: i64) -> (String, String) {
    let total = (start + offset).rem_euclid(DAY);
    (format!("{:02}", total / 60), format!("{:02}", total % 60))
}

/// 割り振り。できなければ `Err`(画面に出す断り)
#[derive(Clone, Default, Debug)]
pub struct Plan {
    pub slots: Vec<Window>,
    pub step: i64,
    /// 休憩を挟む行(挟まなければ `None`)
    pub break_indexes: Vec<Option<usize>>,
    pub pinned: BTreeSet<usize>,
}

/// 休憩を飛ばして割り振る
pub fn split(stops: &[Dec], total: i64, rests: &[Window], weights: &[Dec], origin: i64, step: i64) -> Result<Plan, String> {
    let mut windows = rests.to_vec();
    windows.sort();
    let mut plan = even(stops, total - windows.iter().map(|w| w.1).sum::<i64>(), weights, origin, step)?;
    for (at, length) in windows {
        let mut crossing = None;
        for (index, (a, b)) in plan.slots.iter_mut().enumerate() {
            if *a >= at && *a > 0 {
                *a += length;
                *b += length;
            } else if *b >= at {
                *b += length;
                crossing = Some(index);
            }
        }
        plan.break_indexes.push(crossing);
    }
    Ok(plan)
}

fn even(stops: &[Dec], total: i64, weights: &[Dec], origin: i64, mut step: i64) -> Result<Plan, String> {
    let n = stops.len();
    if n == 0 {
        return Err("割り振る行がありません(ロット№・枚数・停止などを打った行が1つもありません)".into());
    }
    if total <= 0 {
        return Err("直の長さが分かりません(時間マスタの開始・終了を確かめてください)".into());
    }
    let stop_total: Dec = stops.iter().sum();
    let work = &Dec::from(total) - &stop_total;
    if work < Dec::from(n as i64) {
        return Err(if work.negative() {
            format!("停止の合計 {stop_total} 分が、直の長さ {total} 分より長いので割り振れません")
        } else {
            format!("{n}行に {work} 分しか残らず、1行に1分も渡らないので割り振れません(直の長さ {total} 分・停止の合計 {stop_total} 分)")
        });
    }
    let plain = vec![Dec::from(1); n];
    let weights = if weights.len() != n || weights.iter().any(|w| !w.positive()) { &plain } else { weights };
    let weight_total: Dec = weights.iter().sum();
    let shares: Vec<Dec> = weights.iter().map(|w| &(&work * w) / &weight_total).collect();
    if &work / &Dec::from(n as i64) < Dec::from(step) {
        step = 1;
    }
    let (unit, shift) = (Dec::from(step), origin.rem_euclid(step));
    let snap = |v: &Dec, to: To| (&(v + &Dec::from(shift)) / &unit).whole(to) * step - shift;
    let ceil = |v: &Dec| (v / &unit).whole(To::Ceiling) * step;
    let least: Vec<i64> = stops.iter().map(|s| ceil(s).max(step)).collect();
    let (mut slots, mut start, mut ideal) = (Vec::new(), 0, Dec::from(0));
    for (index, (stop, share)) in stops.iter().zip(&shares).enumerate() {
        ideal = &ideal + &(stop + share);
        let last = index == n - 1;
        let reserve: i64 = least[index + 1..].iter().sum();
        let mut end = if last { total } else { snap(&ideal, To::Nearest).min(snap(&Dec::from(total - reserve), To::Floor)) };
        let floor = start + if stop.positive() { ceil(stop) } else { i64::from(step == 1) };
        if !last {
            end = end.max(floor);
            if end <= start {
                end = start + step;
            }
        }
        if Dec::from(end - start) < *stop || end <= start || end > total {
            return Err("刻みに寄せると直の中に収まりません(停止の分が大きい行が続いています)。停止の分を確かめてください".into());
        }
        slots.push((start, end));
        start = end;
    }
    Ok(Plan { slots, step, ..Plan::default() })
}

/// 時刻を打ってある休憩(`pins`)が、その行の中に入るように分けて割り振る
pub fn split_pinned(stops: &[Dec], total: i64, pins: &[(usize, i64, i64)], rests: &[Window], weights: &[Dec], origin: i64, step: i64) -> Result<Plan, String> {
    let n = stops.len();
    let plain = vec![Dec::from(1); n];
    let weights = if weights.len() == n { weights } else { &plain };
    let plan = split(stops, total, rests, weights, origin, step)?;
    let mut sorted = pins.to_vec();
    sorted.sort();
    for (index, w0, w1) in sorted {
        if index >= n || w0 < 0 || w1 > total || w1 <= w0 {
            continue;
        }
        let (a, b) = plan.slots[index];
        if a <= w0 && w1 <= b {
            continue;
        }
        let (cut, left_n) = if a > w0 { (w0, index) } else { (w1, index + 1) };
        if !(0 < left_n && left_n < n && 0 < cut && cut < total) || rests.iter().any(|(at, length)| *at < cut && cut < at + length) {
            continue;
        }
        let left_pins: Vec<_> = pins.iter().copied().filter(|p| p.0 < left_n && p.2 <= cut).collect();
        let right_pins: Vec<_> = pins.iter().filter(|p| p.0 >= left_n && p.1 >= cut).map(|p| (p.0 - left_n, p.1 - cut, p.2 - cut)).collect();
        let left_rests: Vec<_> = rests.iter().copied().filter(|r| r.0 + r.1 <= cut).collect();
        let right_rests: Vec<_> = rests.iter().filter(|r| r.0 >= cut).map(|r| (r.0 - cut, r.1)).collect();
        let left = split_pinned(&stops[..left_n], cut, &left_pins, &left_rests, &weights[..left_n], origin, step);
        let right = split_pinned(&stops[left_n..], total - cut, &right_pins, &right_rests, &weights[left_n..], origin + cut, step);
        let (Ok(mut left), Ok(right)) = (left, right) else { continue };
        left.step = left.step.min(right.step);
        left.slots.extend(right.slots.iter().map(|(x, y)| (x + cut, y + cut)));
        left.break_indexes.extend(right.break_indexes.iter().map(|i| i.map(|i| i + left_n)));
        left.pinned.insert(index);
        left.pinned.extend(right.pinned.iter().map(|i| i + left_n));
        return Ok(left);
    }
    Ok(plan)
}
