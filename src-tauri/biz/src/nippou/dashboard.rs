//! グラフの画面(元: `presenters/dashboard.py` と `app/routes/graph.py` の数え方)

use std::collections::{BTreeSet, HashMap};

use chrono::NaiveDateTime;
use nippou_core::date::Date;
use nippou_core::day::ShiftSummary;
use serde_json::{json, Value as J};

use super::formula::{day_steps, period_steps, totals};
use super::store::Kept;
use super::summary::{by_day, by_shift, points, rollup, rows, Item, Point, Reading, Seen};
use crate::numeric::format_fixed;
use crate::pynum::{round, sum, Num, NumError};

const DONUT_LIMIT: usize = 6;
const REST: &str = "その他";
const CAT_REST: &str = "cat-10";
/// 棒を積む順
const STACK: [&str; 6] = ["1直", "2直", "3直", "日勤", "4直", "5直"];

fn mark_of(shift: &str) -> Option<&'static str> {
    STACK.iter().position(|s| *s == shift).map(|i| ["shift-1", "shift-2", "shift-3", "shift-day", "cat-7", "cat-9"][i])
}

/// 直の並び。積む順 → 知らない直は名前の順
fn stack_order<'a>(seen: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    let seen: BTreeSet<&str> = seen.map(String::as_str).collect();
    STACK.iter().copied().filter(|s| seen.contains(s)).map(|s| *seen.get(s).unwrap_or(&s)).chain(seen.iter().copied().filter(|s| !STACK.contains(s))).collect()
}

/// 画面のタイル1枚。使わない欄は空のまま
struct Tile {
    key: &'static str,
    title: String,
    kind: &'static str,
    note: String,
    unit: &'static str,
    value: String,
    labels: Vec<String>,
    values: Vec<f64>,
    series: Vec<J>,
    target: Vec<f64>,
    slices: Vec<J>,
    columns: Vec<&'static str>,
    rows: Vec<Vec<String>>,
    total: String,
    link: (&'static str, &'static str),
    empty: String,
    tone: &'static str,
    point_classes: Vec<&'static str>,
    steps: Vec<J>,
    has_data: bool,
}

fn tile(key: &'static str, title: &str, kind: &'static str, note: &str, unit: &'static str) -> Tile {
    Tile {
        key, title: title.into(), kind, note: note.into(), unit, value: String::new(), labels: vec![], values: vec![], series: vec![], target: vec![], slices: vec![], columns: vec![], rows: vec![],
        total: String::new(), link: ("", ""), empty: "この期間のデータはありません".into(), tone: "", point_classes: vec![], steps: vec![], has_data: false,
    }
}

impl Tile {
    fn json(&self) -> J {
        json!({"key": self.key, "title": self.title, "kind": self.kind, "note": self.note, "unit": self.unit, "value": self.value, "labels": self.labels, "values": self.values, "series": self.series,
               "target": self.target, "target_title": "目標値", "slices": self.slices, "columns": self.columns, "rows": self.rows, "total": self.total, "link": self.link.0, "link_text": self.link.1,
               "empty": self.empty, "has_data": self.has_data, "tone": self.tone, "point_classes": self.point_classes, "steps": self.steps})
    }
    fn plot(mut self, labels: Vec<String>, values: Vec<f64>, tone: &'static str) -> Self {
        self.has_data = values.iter().any(|v| *v != 0.0);
        (self.labels, self.values, self.tone) = (labels, values, tone);
        self
    }
    fn table(mut self, columns: &[&'static str], rows: Vec<Vec<String>>) -> Self {
        self.has_data = !rows.is_empty();
        (self.columns, self.rows) = (columns.to_vec(), rows);
        self
    }
    fn pie(mut self, (slices, total): (Vec<J>, f64)) -> Num<Self> {
        self.has_data = !slices.is_empty();
        (self.slices, self.total) = (slices, format_fixed(total, 0)?);
        Ok(self)
    }
}

/// 数字のタイル
fn figure(key: &'static str, title: &str, note: &str, (value, digits): (f64, usize), unit: &'static str, tone: &'static str) -> Num<Tile> {
    let value = format_fixed(value, digits)?;
    Ok(Tile { value, tone, has_data: true, empty: "まだ保存がありません".into(), ..tile(key, title, "number", note, unit) })
}

/// 数字に「式」を付ける
fn with_steps(mut t: Tile, all: &[J], keys: &[&str]) -> Tile {
    t.steps = keys.iter().filter_map(|k| all.iter().find(|s| s["key"] == *k)).cloned().collect();
    t
}

fn linked(mut t: Tile, to: &'static str, text: &'static str) -> Tile {
    t.link = (to, text);
    t
}

fn amount(rows: &[ShiftSummary], of: impl Fn(&ShiftSummary) -> f64) -> f64 {
    sum(rows.iter().map(of))
}

fn today_tiles(rows: &[ShiftSummary], day: &str, cumulative: f64, period: &str) -> Num<Vec<Tile>> {
    let steps = day_steps(rows, cumulative, period)?;
    let (weight, operating) = (amount(rows, ShiftSummary::weight_ton), amount(rows, ShiftSummary::operating_minutes));
    let hours = operating / 60.0;
    let t = totals(rows);
    Ok(vec![
        linked(figure("today_weight", "本日の合計重量", day, (weight, 2), "t", "qty")?, "/records", "紙を見る"),
        figure("today_count", "本日の合計枚数", day, (amount(rows, |r| r.quantity), 0), "枚", "qty")?,
        with_steps(figure("today_rate", "本日の稼働率", day, (t.rate, 1), "%", "dur")?, &steps, &["day_shifts", "day_whole", "day_stop", "day_rate"]),
        with_steps(figure("today_stop", "本日の停止時間", day, (t.stopped, 0), "分", "stop")?, &steps, &["day_stop"]),
        with_steps(figure("today_operating", "本日の稼働時間", day, (operating, 0), "分", "dur")?, &steps, &["day_whole", "day_stop", "day_operating"]),
        with_steps(figure("today_productivity", "本日の生産性", day, (if hours > 0.0 { weight / hours } else { 0.0 }, 2), "t/h", "qty")?, &steps, &["day_operating", "day_productivity"]),
        linked(with_steps(figure("cumulative_count", "累積枚数", period, (cumulative, 0), "枚", "cumulative")?, &steps, &["day_cumulative"]), "/agg", "ロット別を見る"),
    ])
}

fn period_tiles(rows: &[ShiftSummary], note: &str) -> Num<Vec<Tile>> {
    let steps = period_steps(rows, note)?;
    let t = totals(rows);
    let weight = amount(rows, ShiftSummary::weight_ton);
    Ok(vec![
        linked(figure("period_weight", "期間の合計重量", note, (weight, 2), "t", "qty")?, "/agg", "表で見る"),
        linked(figure("period_count", "期間の合計枚数", note, (amount(rows, |r| r.quantity), 0), "枚", "cumulative")?, "/agg", "ロット別を見る"),
        with_steps(figure("period_rate", "期間の稼働率", note, (t.rate, 1), "%", "dur")?, &steps, &["period_shifts", "period_whole", "period_stop", "period_operating", "period_rate"]),
        with_steps(figure("period_stop", "期間の停止時間", note, (t.stopped, 0), "分", "stop")?, &steps, &["period_stop"]),
        with_steps(figure("period_operating", "期間の稼働時間", note, (t.operating, 0), "分", "dur")?, &steps, &["period_whole", "period_stop", "period_operating"]),
        with_steps(figure("period_productivity", "期間の生産性", note, (if t.hours > 0.0 { weight / t.hours } else { 0.0 }, 2), "t/h", "qty")?, &steps, &["period_operating", "period_productivity"]),
    ])
}

/// 円の切り分け。多いときは、小さいものを「その他」へ
fn slices(pairs: Vec<(String, f64)>, mark: impl Fn(usize, &str) -> &'static str) -> (Vec<J>, f64) {
    let mut kept: Vec<(String, f64)> = pairs.into_iter().filter(|(_, v)| *v > 0.0).collect();
    kept.sort_by(|a, b| b.1.total_cmp(&a.1));
    if kept.len() > DONUT_LIMIT {
        let rest = sum(kept.drain(DONUT_LIMIT..).map(|(_, v)| v));
        kept.push((REST.into(), rest));
    }
    let total = sum(kept.iter().map(|(_, v)| *v));
    let out = kept.iter().enumerate().map(|(i, (label, v))| json!({"label": label, "value": round(*v, 1), "pct": if total != 0.0 { round(v / total * 100.0, 1) } else { 0.0 }, "mark": mark(i, label)})).collect();
    (out, total)
}

fn stop_tiles(shifts: &[ShiftSummary], items: &[Item], scope: &str) -> Num<[Tile; 2]> {
    const KINDS: [(&str, &str); 4] = [("管理ロス設備停止", "stop-loss"), ("段取り・突発停止", "stop-sudden"), ("ハンドリング停止", "stop-handling"), ("その他停止", CAT_REST)];
    const CATS: [&str; 9] = ["cat-1", "cat-2", "cat-3", "cat-4", "cat-5", "cat-6", "cat-7", "cat-8", "cat-9"];
    let empty = format!("{scope}の停止入力はありません");
    let of = [amount(shifts, |r| r.management_loss), amount(shifts, |r| r.sudden_stop), amount(shifts, |r| r.handling_stop), amount(shifts, |r| r.other_stop)];
    let kinds = slices(KINDS.iter().zip(of).map(|((label, _), v)| (label.to_string(), v)).collect(), |_, label| KINDS.iter().find(|k| k.0 == label).map_or("", |k| k.1));
    let each = slices(items.iter().map(|i| (i.text(), i.minutes)).collect(), |i, label| if label == REST { CAT_REST } else { CATS[i % 9] });
    Ok([
        Tile { empty: empty.clone(), ..tile("stop_kinds", "停止の内訳(分類)", "donut", scope, "分") }.pie(kinds)?,
        Tile { empty, ..tile("stop_items", "停止の項目ごと", "donut", &format!("{scope} / 長い順"), "分") }.pie(each)?,
    ])
}

fn shift_tiles(shifts: &[ShiftSummary], scope: &str) -> [Tile; 2] {
    let labels: Vec<String> = shifts.iter().map(|r| r.shift.clone()).collect();
    let none = |why: &str| if shifts.is_empty() { format!("{scope}の保存データはまだありません") } else { format!("{scope}の直({})は{why}", labels.join("・")) };
    let bar = |key, title: &str, unit, tone, why: &str, values: Vec<f64>| {
        Tile { empty: none(why), point_classes: shifts.iter().map(|r| mark_of(&r.shift).unwrap_or("")).collect(), ..tile(key, title, "bar", scope, unit).plot(labels.clone(), values, tone) }
    };
    [bar("shift_weight", "直別の重量", "t", "qty", "重量が0です(単重・重量が未入力)", shifts.iter().map(|r| round(r.weight_ton(), 3)).collect()),
     bar("shift_stop", "直別の停止時間", "分", "stop", "停止が0分です", shifts.iter().map(|r| round(r.stop_total(), 1)).collect())]
}

fn series(key: &str, title: &str, kind: &str, axis: &str, stack: &str, mark: &str, values: Vec<f64>) -> (J, bool) {
    let has = values.iter().any(|v| *v != 0.0);
    (json!({"key": key, "title": title, "kind": kind, "unit": "枚", "axis": axis, "values": values, "stack": stack, "mark": mark}), has)
}

fn cumulative_tile(points: &[Point], note: &str, target: f64) -> Tile {
    let each = |of: &dyn Fn(&Point) -> f64| points.iter().map(|p| round(of(p), 1)).collect::<Vec<f64>>();
    let mut all: Vec<(J, bool)> = stack_order(points.iter().flat_map(|p| p.by_shift.keys())).into_iter().map(|shift| {
        series(&format!("count_{shift}"), shift, "bar", "left", "day", mark_of(shift).unwrap_or("cat-6"), each(&|p| p.by_shift.get(shift).copied().unwrap_or(0.0)))
    }).collect();
    if all.is_empty() {
        all.push(series("count", "その日の枚数", "bar", "left", "", "qty", each(&|p| p.sum.quantity)));
    }
    all.push(series("cumulative", "累積枚数", "line", "right", "", "cumulative", each(&|p| p.cumulative)));
    if target != 0.0 && !points.is_empty() {
        all.push(series("target", "目標値", "line", "right", "", "goal", (1..=points.len()).map(|k| round(target * k as f64, 1)).collect()));
    }
    let mut out = tile("trend_cumulative", "直枚数・累積枚数の推移", "combo", note, "枚");
    out.has_data = all.iter().any(|(_, has)| *has);
    out.labels = points.iter().map(|p| p.sum.report_date.clone()).collect();
    out.series = all.into_iter().map(|(s, _)| s).collect();
    out
}

fn tables(shifts: &[ShiftSummary], items: &[Item], scope: &str) -> Num<[Tile; 2]> {
    let n = format_fixed;
    let each = shifts.iter().map(|r| {
        Ok(vec![r.shift.clone(), n(r.quantity, 0)?, n(r.weight_ton(), 2)?, n(r.work_minutes, 0)?, n(r.management_loss, 0)?, n(r.sudden_stop, 0)?, n(r.handling_stop, 0)?, n(r.other_stop, 0)?,
                n(r.operating_rate(), 1)?, n(r.productivity(), 2)?])
    }).collect::<Num<_>>()?;
    let stops = items.iter().map(|s| Ok(vec![s.text(), s.kind.name().into(), s.times.to_string(), n(s.minutes, 0)?])).collect::<Num<_>>()?;
    Ok([
        Tile { empty: format!("{scope}の保存データはまだありません"), ..tile("shift_table", &format!("{scope}の直別集計"), "table", scope, "") }
            .table(&["直", "枚数", "重量(t)", "作業(分)", "管理ロス", "突発", "ﾊﾝﾄﾞﾘﾝｸﾞ", "その他", "稼働率(%)", "生産性(t/h)"], each),
        Tile { empty: format!("{scope}の停止入力はありません"), ..tile("stop_table", "停止の項目(表)", "table", &format!("{scope} / 長い順"), "") }.table(&["記号・内訳", "分類", "回数", "時間(分)"], stops),
    ])
}

/// 3けたごとに「,」
pub(super) fn commas(text: &str) -> String {
    let (sign, rest) = text.strip_prefix('-').map_or(("", text), |r| ("-", r));
    let (whole, tail) = rest.split_once('.').map_or((rest, String::new()), |(w, t)| (w, format!(".{t}")));
    let grouped: Vec<&str> = (0..whole.len()).rev().step_by(3).map(|end| &whole[(end + 1).saturating_sub(3)..=end]).collect();
    format!("{sign}{}{tail}", grouped.into_iter().rev().collect::<Vec<_>>().join(","))
}

fn target_text(target: f64) -> String {
    if target == 0.0 {
        String::new()
    } else if target == target.trunc() {
        commas(&format!("{target:.0}"))
    } else {
        commas(&format!("{target:.1}"))
    }
}

fn sums(kept: &[Kept]) -> Vec<ShiftSummary> {
    kept.iter().map(|k| ShiftSummary { lots: Vec::new(), report_date: k.sum.report_date.clone(), line: k.sum.line.clone(), shift: k.sum.shift.clone(), worker: String::new(), day_shift: String::new(), reason: String::new(), ..k.sum }).collect()
}

fn broken(e: NumError) -> String {
    e.0.into()
}

/// その日の集計。日付が読めなければ空
fn of_day(read: &Reading, report_date: &str) -> Seen<Vec<Kept>> {
    Date::parse(report_date).map_or(Ok(Vec::new()), |d| read.shifts(d, d))
}

/// 画面を開いたとき・読み直したときの全部のタイル
pub fn view(read: &Reading, report_date: &str, start: Date, end: Date, period: bool, target: Option<f64>, now: NaiveDateTime) -> Seen<J> {
    let kept = read.shifts(start, end)?;
    let note = format!("{} 〜 {}", start.iso(), end.iso());
    let (points, history) = (points(&kept), by_day(&kept));
    let day = if period { Vec::new() } else { of_day(read, report_date)? };
    let shown = if period { &kept } else { &day };
    let (lots, scope) = (rows(shown), if period { "期間" } else { "本日" });
    let items = rollup(&lots);
    let shifts = if period { by_shift(&kept) } else { sums(&day) };
    let goal = target.unwrap_or(0.0);
    let pending = read.pending()?;
    let build = || -> Num<Vec<Tile>> {
        let mut out = if period { period_tiles(&sums(&kept), &note)? } else { today_tiles(&shifts, report_date, points.last().map_or(0.0, |p| p.cumulative), &note)? };
        out.push(Tile {
            value: pending.to_string(), has_data: true, tone: if pending > 0 { "todo" } else { "ok" }, link: ("/settings", "共有へ保存する画面へ"),
            ..tile("pending", "共有へ未保存", "number", "手元には保存済み。まだ共有へ書いていないページ", "件")
        });
        out.extend(shift_tiles(&shifts, scope));
        out.extend(stop_tiles(&shifts, &items, scope)?);
        out.push(cumulative_tile(&points, &note, goal));
        let labels: Vec<String> = history.iter().map(|r| r.report_date.clone()).collect();
        let trend = |key, title: &str, unit, tone, values: Vec<f64>| tile(key, title, "line", &note, unit).plot(labels.clone(), values, tone);
        out.push(trend("trend_weight", "日別の重量推移", "t", "qty", history.iter().map(|r| round(r.weight_ton(), 3)).collect()));
        out.push(trend("trend_rate", "日別の稼働率推移", "%", "dur", history.iter().map(|r| round(r.operating_rate(), 1)).collect()));
        let mut count = trend("trend_count", "日別の枚数推移", "枚", "qty", history.iter().map(|r| round(r.quantity, 1)).collect());
        if goal != 0.0 {
            count.target = vec![round(goal, 1); labels.len()];
        }
        out.push(count);
        out.extend(tables(&shifts, &items, scope)?);
        Ok(out)
    };
    let tiles = build().map_err(broken)?;
    let choices: Vec<J> = tiles.iter().filter(|t| !matches!(t.kind, "number" | "table")).map(|t| json!({"key": t.key, "title": t.title})).collect();
    Ok(json!({"report_date": report_date, "line": read.line, "start": start.iso(), "end": end.iso(), "mode": if period { "period" } else { "day" }, "tiles": tiles.iter().map(Tile::json).collect::<Vec<_>>(),
              "target": target, "target_text": target_text(goal), "choices": choices, "generated_at": now.format("%H:%M").to_string()}))
}

/// 直ごとの折れ線・棒(日の並びに合わせる)
#[derive(Default)]
struct Part {
    weight: Vec<f64>,
    count: Vec<f64>,
    rate: Vec<Option<f64>>,
}

/// 期間の推移(大きいグラフ)
pub fn history(read: &Reading, start: Date, end: Date, target: Option<f64>) -> Seen<J> {
    let kept = read.shifts(start, end)?;
    let days = by_day(&kept);
    let (labels, size): (Vec<&str>, usize) = (days.iter().map(|d| d.report_date.as_str()).collect(), days.len());
    let goal = target.filter(|t| *t != 0.0);
    let goals: Vec<f64> = goal.map_or(Vec::new(), |t| vec![round(t, 1); size]);
    let mut parts: HashMap<&String, Part> = HashMap::new();
    for s in kept.iter().map(|k| &k.sum) {
        let Some(i) = labels.iter().position(|d| *d == s.report_date) else { continue };
        let p = parts.entry(&s.shift).or_insert_with(|| Part { weight: vec![0.0; size], count: vec![0.0; size], rate: vec![None; size] });
        p.weight[i] = round(p.weight[i] + s.weight_ton(), 3);
        p.count[i] = round(p.count[i] + s.quantity, 1);
        p.rate[i] = Some(round(s.operating_rate(), 1));
    }
    let order = stack_order(parts.keys().copied());
    let split = |key: &str, unit: &str| -> Vec<J> {
        order.iter().filter_map(|shift| parts.iter().find(|(s, _)| s.as_str() == *shift)).map(|(shift, p)| {
            let mut one = json!({"title": shift, "mark": mark_of(shift).unwrap_or("cat-6"), "key": format!("{key}_{shift}"), "unit": unit, "kind": if key == "rate" { "line" } else { "bar" },
                                 "values": match key { "weight" => json!(p.weight), "count" => json!(p.count), _ => json!(p.rate) }});
            if key != "rate" {
                one["stack"] = json!("day");
            }
            one
        }).collect()
    };
    let counts: Vec<f64> = days.iter().map(|d| round(d.quantity, 1)).collect();
    let mut all = [
        json!({"key": "weight", "title": "日別重量推移", "unit": "t", "kind": "line", "values": days.iter().map(|d| round(d.weight_ton(), 3)).collect::<Vec<_>>()}),
        json!({"key": "count", "title": "日別枚数推移", "unit": "枚", "kind": "line", "values": counts, "target": goals}),
        json!({"key": "rate", "title": "日別稼働率推移", "unit": "%", "kind": "line", "values": days.iter().map(|d| round(d.operating_rate(), 1)).collect::<Vec<_>>()}),
    ];
    if !order.is_empty() {
        all[0]["parts"] = json!(split("weight", "t"));
        let mut mine = split("count", "枚");
        mine.push(json!({"key": "target", "title": "目標", "kind": "line", "unit": "枚", "values": goals}));
        all[1]["parts"] = json!(mine);
        all[2]["parts"] = json!(split("rate", "%"));
    }
    let total = round(sum(counts.iter().copied()), 1);
    // 1日も無ければ、足す物が無い(整数の 0)
    let cumulative = if counts.is_empty() { json!(0) } else { json!(total) };
    Ok(json!({"start": start.iso(), "end": end.iso(), "line": read.line, "labels": labels, "series": all, "summary": {
        "cumulative": cumulative, "days": size, "target": target, "target_total": goal.map(|g| round(g * size as f64, 1)),
        "rate_pct": goal.filter(|_| size > 0).map(|g| round(total / (g * size as f64) * 100.0, 1)), "hit_days": goal.map(|g| counts.iter().filter(|v| **v >= g).count())}}))
}

/// 締めの画面の「本日の直」
pub fn today(read: &Reading, report_date: &str) -> Seen<J> {
    let kept = of_day(read, report_date)?;
    let lots = rows(&kept);
    let each = |of: fn(&ShiftSummary) -> f64, places| kept.iter().map(|k| round(of(&k.sum), places)).collect::<Vec<f64>>();
    Ok(json!({"report_date": report_date, "labels": kept.iter().map(|k| &k.sum.shift).collect::<Vec<_>>(),
        "series": [{"key": "weight", "title": "直別重量", "unit": "t", "kind": "bar", "values": each(ShiftSummary::weight_ton, 3)}, {"key": "stop", "title": "直別停止時間", "unit": "分", "kind": "bar", "values": each(ShiftSummary::stop_total, 1)}],
        "table": kept.iter().map(|k| {
            let s = &k.sum;
            json!({"shift": s.shift, "count": round(s.quantity, 1), "weight_ton": round(s.weight_ton(), 2), "work_minutes": round(s.work_minutes, 1), "loss": round(s.management_loss, 1), "sudden": round(s.sudden_stop, 1),
                   "handling": round(s.handling_stop, 1), "other": round(s.other_stop, 1), "rate": round(s.operating_rate(), 1), "productivity": round(s.productivity(), 2)})
        }).collect::<Vec<_>>(),
        "stops": rollup(&lots).iter().map(|s| json!({"code": s.code, "label": s.reason, "text": s.text(), "kind": s.kind.name(), "count": s.times, "minutes": round(s.minutes, 1)})).collect::<Vec<_>>()}))
}
