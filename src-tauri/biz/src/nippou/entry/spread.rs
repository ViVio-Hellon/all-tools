//! 時間を割り振る(元: `app/routes/entry.py` の `_distribute` `_pick_lot` `_add_breaks`)

use std::collections::{BTreeMap, BTreeSet};

use chrono::Timelike;
use serde_json::{json, Value as J};

use super::around::previous_of;
use super::clock::date_text;
use super::dec::Dec;
use super::grid::{Grid, ROWS};
use super::screen::{error, grid_json, option_json, typed, Out, Screen};
use super::split::{self, adjust_weights, clock, free_slot, lot_runs, pack_weights, plan_breaks, row_packs, split_pinned, BreakPlan, Factors, Plan, RowKind, Span, STEP};
use super::times::{hhmm, stamp, stop_total};
use super::{get, trim, Fields, DAY, STOPS};
use crate::nippou::lots::day_of;
use crate::nippou::rest;
use crate::nippou::store::{Done, PageKey, Store};

/// ページと行
type Spot = (i64, i64);

fn place(many: bool, (page, row): Spot) -> String {
    if many { format!("{page}ページ {row}行目") } else { format!("{row}行目") }
}

fn minutes(v: &Dec) -> String {
    v.plain().fixed()
}

fn at(start: i64, offset: i64) -> String {
    let (h, m) = clock(start, offset);
    format!("{h}:{m}")
}

/// 前の直の最後のロットと VC
pub fn last_lot(store: &Store, (date, line, shift): (&str, &str, &str)) -> Done<Option<(String, String)>> {
    let Some((name, day)) = day_of(date).and_then(|d| previous_of(shift, d)) else { return Ok(None) };
    let (mut lot, mut vc) = (String::new(), String::new());
    for page in store.entry_pages(&(date_text(day), line.into(), name.into()))? {
        for row in &page.rows {
            if !row.trim("LOT").is_empty() {
                (lot, vc) = (row.trim("LOT").into(), row.trim("VC").into());
            } else if !row.trim("VC").is_empty() && !lot.is_empty() {
                vc = row.trim("VC").into();
            }
        }
    }
    Ok((!lot.is_empty()).then_some((lot, vc)))
}

/// 選んだロットの範囲
struct Picked {
    first: usize,
    last: usize,
    start: i64,
    total: i64,
    info: J,
}

struct Sheet<'a> {
    targets: &'a [Spot],
    rows: &'a [Fields],
    kinds: &'a [RowKind],
    shift: &'a str,
    start: i64,
    total: i64,
}

fn pick_lot(s: &Sheet, screen: &Screen, focus: Option<Spot>) -> Result<Picked, String> {
    let n = s.targets.len();
    if n == 0 {
        return Err("割り振る行がありません(ロット№・枚数・停止などを打った行が1つもありません)".into());
    }
    let starts: Vec<usize> = s.kinds.iter().enumerate().filter(|(_, k)| k.change).map(|(i, _)| i).collect();
    let pick = focus.and_then(|f| s.targets.iter().position(|t| *t == f)).unwrap_or(n - 1);
    let first = starts.iter().copied().filter(|i| *i <= pick).max().unwrap_or(0);
    let last = starts.iter().copied().filter(|i| *i > pick).min().unwrap_or(n) - 1;
    if s.kinds[last].lot.is_empty() {
        return Err("ロット№を打った行がありません。ロット№を打ってから押してください".into());
    }
    let many = s.targets.iter().map(|t| t.0).collect::<BTreeSet<_>>().len() > 1;
    let name = |i: usize| place(many, s.targets[i]);
    let time = |i: usize, hour: &str, minute: &str| {
        let (h, m) = (trim(&s.rows[i], hour), trim(&s.rows[i], minute));
        if h.is_empty() || m.is_empty() { None } else { hhmm(&format!("{h}:{m}")) }
    };
    let (begin, from) = if first == 0 {
        (s.start, "直の開始".to_string())
    } else {
        let Some(end) = time(first - 1, "SZ", "SH") else {
            return Err(format!("前のロットの最後の行({})に終了の時刻がありません。先にそのロットを割り振るか、終了の時刻を打ってから押してください", name(first - 1)));
        };
        (end, format!("前のロットの続き({}の終了)", name(first - 1)))
    };
    let more = last < n - 1;
    let (finish, until) = if let Some(end) = time(last, "SZ", "SH") {
        (end, format!("{}の終了", name(last)))
    } else if let Some(next) = more.then(|| time(last + 1, "KZ", "KH")).flatten() {
        (next, format!("次のロットの始まり({}の開始)", name(last + 1)))
    } else if more {
        return Err(format!("そのロットの最後の行({})に終了の時刻がありません。終了の時刻を打ってから押してください(最後のロットでなければ、いまの時刻にはしません)", name(last)));
    } else if screen.ctx.recall.active {
        return Err(format!("前のページや過去の直を開いているあいだは、終わりをいまの時刻にはできません。{}に終了の時刻を打ってから押してください", name(last)));
    } else {
        let (h, m) = stamp(screen.now.hour(), screen.now.minute());
        let now = hhmm(&format!("{h}:{m}")).unwrap_or(0);
        if (now - s.start).rem_euclid(DAY) > s.total {
            return Err(format!("いま({h}:{m})は{}の時間の外なので割り振れません。{}に終了の時刻を打つか、「時間を割り振る」を使ってください", s.shift, name(last)));
        }
        (now, "いまの時刻".into())
    };
    let (at_begin, at_end) = ((begin - s.start).rem_euclid(DAY), (finish - s.start).rem_euclid(DAY));
    let (b, e) = (at(begin, 0), at(finish, 0));
    if at_begin >= s.total {
        return Err(format!("前のロットの終わり({b})が{}の外なので割り振れません", s.shift));
    }
    if at_end > s.total {
        return Err(format!("{until}({e})が{}の時間の外なので割り振れません", s.shift));
    }
    if at_end <= at_begin {
        return Err(format!("{from} {b} から{until} {e} までに時間がないので割り振れません"));
    }
    Ok(Picked {
        first, last, start: begin.rem_euclid(DAY), total: at_end - at_begin,
        info: json!({"lot": s.kinds[last].lot, "from": from, "until": until, "first_row": name(first), "last_row": name(last), "start": b, "end": e, "note": ""}),
    })
}

/// 1行に足す休憩
pub struct Write {
    at: Spot,
    set: Vec<(&'static str, String)>,
    range: String,
}

#[derive(Default)]
pub struct Added {
    breaks: Vec<J>,
    notes: Vec<String>,
    toast: Vec<String>,
    pub writes: Vec<Write>,
    rest: J,
}

/// 割り振りがまたぐ決まった休憩を、その行の停止「0」に入れる
pub fn add_breaks(b: &BreakPlan, plan: &Plan, targets: &[Spot], all: &[Spot], pages: &BTreeMap<i64, Grid>, start: i64) -> Result<Added, String> {
    let many = pages.len() > 1;
    let told = |i: usize| {
        let r = &b.rests[i];
        format!("{}の休憩「0」{}分{}", place(many, all[r.index]), minutes(&r.minutes), r.clock.map_or(String::new(), |c| format!(" {}", c.text())))
    };
    let mut out = Added::default();
    let (mut work, mut absorbed): (BTreeMap<Spot, Fields>, BTreeSet<usize>) = Default::default();
    let mut crossing = plan.break_indexes.iter();
    for slot in &b.slots {
        if !slot.added() {
            out.notes.push(format!("{} の休憩はもう入っているので足しません({})", slot.begin, slot.present.iter().map(|i| told(*i)).collect::<Vec<_>>().join("・")));
            out.toast.push(format!("{} の休憩はもう入っているので足しませんでした", slot.begin));
            out.breaks.push(json!({"time": slot.begin, "start": slot.begin, "end": slot.end, "minutes": slot.length, "added": false}));
            continue;
        }
        let Some(Some(index)) = crossing.next() else { continue };
        let (page, row) = targets[*index];
        let values = work.entry((page, row)).or_insert_with(|| pages[&page].rows[&row].clone());
        let mine: Vec<&split::TypedRest> = b.rests.iter().filter(|r| all[r.index] == (page, row)).collect();
        let window = rest::normalize(&slot.text());
        let (set, range, resized) = if let Some(short) = mine.iter().find(|r| r.clock.is_none() && r.slot.is_empty() && !absorbed.contains(&r.index)) {
            let rests: Vec<(&str, &str)> = STOPS.into_iter().filter(|(c, _)| rest::is_rest(get(values, c))).collect();
            let mut set: Vec<(&'static str, String)> = STOPS.into_iter().filter(|(c, _)| rests.iter().any(|r| r.0 == *c)).flat_map(|(c, m)| [(c, String::new()), (m, String::new())]).collect();
            let (code, minute) = STOPS.into_iter().find(|(c, _)| *c == rests[0].0).unwrap_or(STOPS[0]);
            set.extend([(code, "0".into()), (minute, slot.length.to_string())]);
            absorbed.insert(short.index);
            let resized = if short.minutes == Dec::from(slot.length) { String::new() } else { format!("その行の休憩「0」({}分)は {}分にします", minutes(&short.minutes), slot.length) };
            (set, window, resized)
        } else {
            let Some((code, minute)) = free_slot(values) else {
                return Err(format!("{}が休憩 {}〜{} をまたぎますが、その行の停止①〜⑤が埋まっていて休憩「0」{}分を入れられません。停止をまとめて欄を1つ空けてから押してください", place(many, (page, row)), slot.begin, slot.end, slot.length));
            };
            let own = rest::normalize(get(values, "break_range"));
            let range = if mine.iter().any(|r| r.clock.is_none()) { own } else if own.is_empty() { window } else { format!("{own}、{window}") };
            (vec![(code, "0".into()), (minute, slot.length.to_string())], range, String::new())
        };
        for (family, value) in &set {
            values.insert((*family).into(), value.clone());
        }
        values.insert("break_range".into(), range.clone());
        let n = set.len();
        let ends = [set[n - 2].0, set[n - 1].0];
        out.writes.push(Write { at: (page, row), set, range });
        out.notes.push(format!("休憩 {}〜{}({}分)は飛ばします。{page}ページ {row}行目が休憩をまたぎます。その行に休憩(停止の記号「0」{}分)を入れます。{}", slot.begin, slot.end, slot.length, slot.length,
                               if resized.is_empty() { String::new() } else { format!("{resized}。") }));
        out.toast.push(format!("{} の休憩を足しました({})", slot.begin, place(many, (page, row))));
        let mut info = json!({"start": slot.begin, "end": slot.end, "minutes": slot.length, "page": page, "row": row, "slot": ends});
        if out.rest.is_null() {
            out.rest = info.clone();
            out.rest["note"] = json!(resized);
            out.rest["clear"] = json!([]);
        }
        info["time"] = json!(slot.begin);
        info["added"] = json!(true);
        out.breaks.push(info);
    }
    let mut said: BTreeSet<usize> = BTreeSet::new();
    for (i, w0, w1, r) in &b.pins {
        let ((a, z), name) = (plan.slots[*i], place(many, targets[*i]));
        let text = b.rests[*r].clock.map_or(String::new(), |c| c.text());
        if a <= *w0 && *w1 <= z {
            if plan.pinned.contains(i) && said.insert(*i) {
                out.notes.push(format!("{name}は、打ってある休憩 {text} をまたぐように割り振ります"));
            }
            continue;
        }
        out.notes.push(format!("{name}の休憩 {text} は、割り振ったあとのその行の時間({}〜{})の外になります。割り振ったあとで休憩の時刻を直してください", at(start, a), at(start, z)));
    }
    if !b.slots.is_empty() {
        for (i, r) in b.rests.iter().enumerate().filter(|(_, r)| r.slot.is_empty() && !absorbed.contains(&r.index) && targets.contains(&all[r.index])) {
            let _ = r;
            out.notes.push(format!("{}は短いので、休憩の時刻の休憩には数えません(そのまま残します)", told(i)));
        }
    }
    Ok(out)
}

pub fn run(s: &mut Screen, lot: bool, screen_key: Option<PageKey>) -> Done<Out> {
    let (date, line, shift, page) = match &screen_key {
        Some(key) => key.clone(),
        None => s.target()?,
    };
    let refuse = |why: &str| Ok(Out::Reply(422, error("cannot_split", why)));
    let (start_text, end_text) = super::clock::Clock::for_line(&s.shifts, &line).bounds_text(&shift);
    let (Some(start), Some(end)) = (hhmm(&start_text), hhmm(&end_text)) else {
        return Ok(Out::Reply(422, error("no_shift", &format!("{shift}の開始・終了時刻が分かりません。設定画面で時間マスタを取り込んでください。"))));
    };
    let total = (end - start).rem_euclid(DAY);
    let mut pages: BTreeMap<i64, Grid> = s.store.entry_pages(&(date.clone(), line.clone(), shift.clone()))?.iter().filter(|p| p.page != page).map(|p| (p.page, Grid::from_page(p))).collect();
    pages.insert(page, Grid::parse(s.payload));
    let all: Vec<Spot> = pages.iter().flat_map(|(n, g)| g.rows.iter().filter(|(_, v)| split::is_filled(v)).map(move |(r, _)| (*n, *r))).collect();
    let all_rows: Vec<Fields> = all.iter().map(|(n, r)| pages[n].rows[r].clone()).collect();
    let before = last_lot(s.store, (&date, &line, &shift))?;
    let all_kinds = lot_runs(&all_rows, before.as_ref().map(|(l, v)| (l.as_str(), v.as_str())));
    let day_work = pages.values().any(|g| g.day_shift);
    let (mut range, mut span_start, mut span_total, mut texts, mut info) = (0..all.len(), start, total, (start_text.clone(), end_text.clone()), J::Null);
    if lot {
        let focus = match &s.payload["focus_row"] {
            v if crate::pyjson::truthy(v) => super::grid::loose_int(v).unwrap_or(0),
            _ => 0,
        };
        let sheet = Sheet { targets: &all, rows: &all_rows, kinds: &all_kinds, shift: &shift, start, total };
        match pick_lot(&sheet, s, (1..=ROWS).contains(&focus).then_some((page, focus))) {
            Err(why) => return refuse(&why),
            Ok(p) => {
                (range, span_start, span_total) = (p.first..p.last + 1, p.start, p.total);
                texts = (p.info["start"].as_str().unwrap_or("").into(), p.info["end"].as_str().unwrap_or("").into());
                info = p.info;
            }
        }
    }
    let (targets, rows, kinds) = (&all[range.clone()], &all_rows[range.clone()], &all_kinds[range.clone()]);
    let stops: Vec<Dec> = rows.iter().map(stop_total).collect();
    let (weights, by_packs) = pack_weights(&rows.iter().map(row_packs).collect::<Vec<_>>());
    let reasons: Vec<(&str, &str)> = s.given["reasons"].as_array().into_iter().flatten().map(|r| (r[0].as_str().unwrap_or(""), r[1].as_str().unwrap_or(""))).collect();
    let (weights, adjust_notes) = adjust_weights(&weights, rows, kinds, &Factors::read(&s.given["factors"]), &split::stop_kinds(reasons));
    let origin = if lot { span_start } else { 0 };
    let chosen: Vec<usize> = range.collect();
    let mut added = Added::default();
    let plan = if day_work {
        if !lot && !split::break_slots(span_start, span_total, false).is_empty() {
            added.rest = json!({"skipped": "昼稼働(有)の直なので、休憩の時間は飛ばしません"});
        }
        split::split(&stops, span_total, &[], &weights, origin, STEP)
    } else {
        let span = Span { shift_start: start, shift_total: total, start: span_start, total: span_total, from_start: lot, window: rest::shift_window(&start_text, &end_text) };
        let b = plan_breaks(&all_rows, &chosen, &span);
        let pins: Vec<(usize, i64, i64)> = b.pins.iter().map(|p| (p.0, p.1, p.2)).collect();
        let plan = split_pinned(&stops, span_total, &pins, if lot { &[] } else { &b.skip }, &weights, origin, STEP);
        if let (Ok(plan), false) = (&plan, lot) {
            match add_breaks(&b, plan, targets, &all, &pages, span_start) {
                Ok(found) => added = found,
                Err(why) => return refuse(&why),
            }
        }
        plan
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(why) => return refuse(&why),
    };
    let overwrite = rows.iter().filter(|v| typed(v, &["KZ", "KH", "SZ", "SH"])).count();
    let placed: Vec<(Spot, String, String)> = targets.iter().zip(&plan.slots).map(|(t, (a, z))| (*t, at(span_start, *a), at(span_start, *z))).collect();
    let numbers: BTreeSet<i64> = targets.iter().map(|t| t.0).collect();
    let count = placed.len();
    let summary = json!({
        "shift": shift, "start": texts.0, "end": texts.1, "minutes": span_total, "lot": info, "count": count, "pages": numbers, "step": plan.step, "overwrite": overwrite,
        "first": placed.first().map(|p| &p.1), "last": placed.last().map(|p| &p.2), "rows": placed.iter().map(|((n, r), a, z)| json!({"page": n, "row": r, "start": a, "end": z})).collect::<Vec<_>>(),
        "rest": added.rest, "breaks": added.breaks, "break_notes": added.notes, "by_packs": by_packs, "weight_note": split::weight_note(by_packs), "adjust_notes": adjust_notes,
    });
    if crate::pyjson::truthy(&s.payload["dry_run"]) {
        return Ok(Out::Reply(200, summary));
    }
    for ((n, r), a, z) in &placed {
        if let Some(grid) = pages.get_mut(n) {
            for (hour, minute, text) in [("KZ", "KH", a), ("SZ", "SH", z)] {
                let (h, m) = text.split_once(':').unwrap_or((text, ""));
                grid.set(*r, hour, h);
                grid.set(*r, minute, m);
            }
        }
    }
    for w in &added.writes {
        if let Some(grid) = pages.get_mut(&w.at.0) {
            w.set.iter().for_each(|(f, v)| grid.set(w.at.1, f, v));
            grid.set(w.at.1, "break_range", &w.range);
        }
    }
    // ほかのページは保存して、開いているページは画面へ返す(保存はふだんの「保存」でする)
    let (mut problem, mut save) = (J::Null, Vec::new());
    for (n, grid) in &mut pages {
        let found = s.recalculate(grid, &shift)?;
        if *n == page {
            problem = option_json(found.as_ref());
        } else if numbers.contains(n) {
            save.push(json!({"page": n, "state": grid_json(grid)}));
        }
    }
    let mut message = match info.get("lot") {
        Some(name) => format!("ロット {} の {count}行に {}〜{}({span_total}分)を割り振りました", name.as_str().unwrap_or(""), texts.0, texts.1),
        None => format!("{shift} {start_text}〜{end_text}({total}分)を {}ページ {count}行に割り振りました", numbers.len()),
    };
    if !added.toast.is_empty() {
        message += &format!("({})", added.toast.join("・"));
    }
    Ok(Out::Go(json!({"key": [date, line, shift], "screen_key": screen_key, "state": grid_json(&pages[&page]), "problem": problem, "save": save, "summary": summary, "message": message, "extra": format!("{date}/{shift} {count}行 {}〜{}", texts.0, texts.1)})))
}
