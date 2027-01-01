//! 標準作業時間・同条件の作業・梱包力の画面(元: `presenters/standard_time.py`)

use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, NaiveDate};
use nippou_core::date::Date;
use serde_json::{json, Value as J};

use super::agg::{named, Table};
use super::operator::{self, Staff};
use super::standard::{self as logic, Criteria, Groups, Key, Power, Range, Sample, Source, Stat, Standard, TEAM_ALL, TEAM_UNKNOWN};
use super::store::Done;
use super::summary::{day, first_file};
use super::text;
use crate::line_names;
use crate::pyjson::{py_str, text_or_empty};
use crate::pynum::{format_g, py_float, round, sum};
use crate::pyos::file_name;
use crate::pystr::squeeze;
use crate::pytime::iso_date;

/// 画面に出す断り(文・欄・番号)
pub struct BadRequest(pub String, pub &'static str, pub u16);

pub type Checked<T> = Result<T, BadRequest>;

/// 答えの形。断りも、答えのうち
pub fn answer(found: Checked<J>) -> J {
    match found {
        Ok(view) => json!({"view": view}),
        Err(BadRequest(message, field, status)) => json!({"refused": {"message": message, "field": field, "status": status}}),
    }
}

/// (見出し, 数の列か) を、表の2つの欄へ
fn heads(columns: &[(&str, bool)]) -> (Vec<String>, Vec<bool>) {
    columns.iter().map(|(name, number)| (name.to_string(), *number)).unzip()
}

pub fn num(value: Option<f64>) -> String {
    value.map_or_else(String::new, |v| format!("{v:.1}"))
}

fn g(v: f64) -> String {
    format_g(v, 6)
}

fn word(value: &J) -> String {
    squeeze(&text_or_empty(value))
}

fn flag(value: &J) -> bool {
    ["1", "true", "on", "yes"].contains(&py_str(value).to_lowercase().as_str())
}

fn amount(value: &J) -> f64 {
    let found = match value {
        J::Bool(b) => Some(f64::from(u8::from(*b))),
        J::Number(n) => n.as_f64(),
        J::String(s) => py_float(s),
        _ => None,
    };
    found.filter(|v| *v > 0.0).unwrap_or(0.0)
}

fn criteria(payload: &J) -> Criteria {
    let t = |name: &str| if payload[name].is_null() { String::new() } else { py_str(&payload[name]) };
    Criteria::parse(&t("purpose_code"), &t("packing_spec_no"), &t("size"), &t("join"))
}

fn warnings(texts: [String; 2]) -> String {
    texts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

fn line_or_all(line: &str) -> String {
    if line.is_empty() { "全ライン".into() } else { line_names::label(line, "") }
}

fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() { other } else { text }
}

/// 頼まれた仕事に共通の、読む所と条件
struct Asked<'a> {
    source: Source<'a>,
    shown: &'a str,
    payload: &'a J,
    /// 画面で選んでいるライン。空なら全ライン
    line: &'a str,
    staff: Staff,
}

impl<'a> Asked<'a> {
    fn of(given: &'a J) -> Self {
        let shown = text(given, "shown");
        Self { source: Source { path: first_file(&given["places"]), name: file_name(shown.as_ref()) }, shown, payload: &given["payload"], line: text(given, "line"), staff: Staff::of(&given["staff"]) }
    }
}

// ------------------------------------------------------------------ 標準
const COLUMNS: [(&str, bool); 17] = [
    ("ライン", false), ("班", false), ("用途コード", false), ("用途名", false), ("包装仕様NO", false), ("サイズ(厚×幅×丈)", false), ("件数", true), ("大きく超過(件)", true),
    ("標準(人分/梱包)", true), ("平均(人分/梱包)", true), ("最小(人分/梱包)", true), ("最大(人分/梱包)", true), ("標準(人分/枚)", true), ("平均(人分/枚)", true), ("最小(人分/枚)", true), ("最大(人分/枚)", true), ("仮", false),
];
const FORMULAS: [&str; 4] = ["式: 標準(人分/梱包)", "式: 平均(人分/梱包)", "式: 標準(人分/枚)", "式: 平均(人分/枚)"];
const TEAM_AT: usize = 1;

#[derive(PartialEq, Clone, Copy)]
enum Group {
    Team,
    Worker,
    Operator,
}

/// 標準の表
pub fn standard(given: &J) -> Done<J> {
    let asked = Asked::of(given);
    let (p, staff) = (asked.payload, &asked.staff);
    let group = match p["group"].as_str() {
        Some("worker") => Group::Worker,
        Some("operator") => Group::Operator,
        _ => Group::Team,
    };
    let (team, criteria, formulas) = (word(&p["team"]), criteria(p), flag(&p["formulas"]));
    let (packages, workers) = (amount(&p["packages"]), amount(&p["workers"]));
    let estimating = packages > 0.0 && workers > 0.0;

    let readout = asked.source.read();
    let mut samples = asked.source.usable(asked.line);
    if group == Group::Operator {
        samples.retain(|s| team.is_empty() || s.team == team);
    }
    let groups = Groups::of(&samples, |s| match group {
        Group::Team => logic::team_names(s),
        Group::Worker => logic::names_of(&s.worker),
        Group::Operator => vec![logic::operator_of(s, staff).0],
    });
    let found = match group {
        Group::Team => readout.standards.clone(),
        Group::Worker => logic::standards(&groups),
        Group::Operator => logic::operator_standards(&groups, staff),
    };
    let roster = |name: &str| staff.teams.get(name).map(String::as_str);
    let picked = found.iter().filter(|st| {
        let of = if group == Group::Worker { roster(&st.key[1]).unwrap_or("") } else { &st.key[1] };
        (asked.line.is_empty() || st.key[0] == asked.line) && (group == Group::Operator || team.is_empty() || of == team) && criteria.matches(&st.key)
    });

    let (mut columns, mut numeric) = heads(&COLUMNS);
    match group {
        Group::Team => {}
        Group::Worker => {
            columns.splice(TEAM_AT..=TEAM_AT, named(&["作業者", "班", "オペレーター"]));
            numeric.splice(TEAM_AT..TEAM_AT, [false, false]);
        }
        Group::Operator => columns[TEAM_AT] = "オペレーター構成".into(),
    }
    let mut estimate_label = String::new();
    if estimating {
        estimate_label = format!("{}梱包を{}人で(分)", g(packages), g(workers));
        columns.insert(columns.len() - 1, estimate_label.clone());
        numeric.insert(numeric.len() - 1, true);
    }
    if formulas {
        columns.extend(named(&FORMULAS));
        if estimating {
            columns.push("式: 見積り".into());
        }
        numeric.resize(columns.len(), false);
    }

    let (mut rows, mut row_marks, mut conditions) = (Vec::new(), Vec::new(), Vec::new());
    for st in picked {
        let [line, name, purpose, spec, size] = &st.key;
        let of = match group {
            Group::Team => name.as_str(),
            Group::Worker => "",
            Group::Operator => &team,
        };
        conditions.push(json!({"line": line, "team": of, "purpose_code": purpose, "packing_spec_no": spec, "size": size}));
        let works = groups.get(&st.key);
        let over = works.iter().filter(|s| logic::overrun_ratio(Some(st), s).is_some()).count();
        row_marks.push(if over > 0 { "over" } else { "" });
        let mut row = vec![line_names::label(line, ""), name.clone(), purpose.clone(), st.purpose_name.clone(), spec.clone(), size.clone(), st.count.to_string(), if st.provisional() { String::new() } else { over.to_string() }];
        row.extend([&st.per_package, &st.per_sheet].iter().flat_map(|s| [s.median, s.mean, s.low, s.high]).map(num));
        if group == Group::Worker {
            row.splice(TEAM_AT + 1..TEAM_AT + 1, [roster(name).unwrap_or(TEAM_UNKNOWN).to_string(), staff.kind(name).unwrap_or(operator::NO_KIND).to_string()]);
        }
        if estimating {
            row.push(num(st.minutes_for(packages, workers)));
        }
        row.push(if st.provisional() { "仮" } else { "" }.into());
        if formulas {
            let values = |per: fn(&Sample) -> Option<f64>| works.iter().filter_map(|s| per(s)).collect::<Vec<_>>();
            let (pkg, sheet) = (values(Sample::per_package), values(Sample::per_sheet));
            row.extend([logic::median_formula(&pkg, "人分/梱包"), logic::mean_formula(&pkg, "人分/梱包"), logic::median_formula(&sheet, "人分/枚"), logic::mean_formula(&sheet, "人分/枚")]);
            if estimating {
                row.push(logic::estimate_formula(st.per_package.median, packages, workers));
            }
        }
        rows.push(row);
    }

    let mut note = vec![line_or_all(asked.line), or(&team, "全部の班").to_string()];
    match group {
        Group::Team => {}
        Group::Worker => note.push("作業者ごと".into()),
        Group::Operator => note.push(format!("オペレーター構成ごと({})", operator::legend())),
    }
    if !criteria.empty() {
        note.push(criteria.describe());
    }
    let table = Table {
        key: "standard_time",
        title: match group {
            Group::Team => "標準作業時間",
            Group::Worker => "標準作業時間(作業者ごと)",
            Group::Operator => "標準作業時間(オペレーター構成ごと)",
        }.into(),
        note: note.join(" / "), columns, numeric, rows, row_marks,
        empty: if readout.standards.is_empty() { "まだ標準がありません ── 「共有へ保存」で送った直の実績から作られます" } else { "この絞り込みに合う条件はありません" }.into(),
    };
    let names = |i: usize| readout.standards.iter().map(|st| st.key[i].as_str()).collect::<BTreeSet<_>>();
    let teams: Vec<&str> = names(1).into_iter().filter(|t| *t != TEAM_ALL).collect();
    Ok(answer(Ok(json!({
        "table": table.json(), "source": readout.source, "warning": warnings([readout.warning.clone(), if group == Group::Team { String::new() } else { staff.warning() }]), "teams": teams, "lines": names(0),
        "samples": readout.samples, "excluded": readout.excluded, "path": asked.shown, "estimate_label": estimate_label, "conditions": conditions,
    }))))
}

// ------------------------------------------------------------------ 期間
fn a_date(value: &J, name: &'static str) -> Checked<Option<NaiveDate>> {
    let text = word(value);
    if text.is_empty() {
        return Ok(None);
    }
    iso_date(&text).map(Some).ok_or_else(|| BadRequest("日付は yyyy-mm-dd の形式で入れてください".into(), name, 400))
}

pub fn in_order(start: NaiveDate, end: NaiveDate) -> Checked<()> {
    if start > end { Err(BadRequest("開始日は終了日以前にしてください".into(), "start", 422)) } else { Ok(()) }
}

/// 期間。どちらも空でよい
struct Span {
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
}

impl Span {
    fn of(payload: &J) -> Checked<Self> {
        let out = Self { start: a_date(&payload["start"], "start")?, end: a_date(&payload["end"], "end")? };
        if let (Some(a), Some(b)) = (out.start, out.end) {
            in_order(a, b)?;
        }
        Ok(out)
    }
    fn note(&self) -> Option<String> {
        let show = |d: Option<NaiveDate>| d.map_or("…".into(), |d| d.to_string());
        (self.start.is_some() || self.end.is_some()).then(|| format!("{} 〜 {}", show(self.start), show(self.end)))
    }
    fn days(&self) -> (Option<Date>, Option<Date>) {
        let core = |d: Option<NaiveDate>| d.and_then(|d| day(&d.to_string()).ok());
        (core(self.start), core(self.end))
    }
}

// ------------------------------------------------------------------ 同条件の作業
const WORKS: [(&str, bool); 22] = [
    ("報告日", false), ("ライン", false), ("直", false), ("班", false), ("作業者", false), ("オペレーター構成", false), ("LOT", false), ("用途コード", false), ("包装仕様NO", false), ("サイズ", false), ("梱包数", true), ("枚数", true),
    ("作業人数", true), ("作業時間(分)", true), ("停止時間(分)", true), ("休憩の時刻", false), ("標準作業時間(分)", true), ("標準との差(分・+は標準より長い)", true), ("大きく超過", false), ("梱包あたり人分", true), ("枚あたり人分", true), ("標準に数えない理由", false),
];
const WORK_FORMULAS: [&str; 4] = ["式: 梱包あたり人分", "式: 枚あたり人分", "式: 標準作業時間", "式: 標準との差"];

/// 同じ条件の作業を1件ずつ
pub fn works(given: &J) -> Done<J> {
    Ok(answer(works_view(&Asked::of(given))))
}

fn works_view(asked: &Asked) -> Checked<J> {
    let p = asked.payload;
    let criteria = criteria(p);
    if criteria.empty() {
        return Err(BadRequest("用途コード・包装仕様NO・サイズのどれかを入れてください(標準の面の表で「抽出」を押すと、条件ごと入ります)".into(), "purpose_code", 422));
    }
    let span = Span::of(p)?;
    let line = if p["line"].is_null() {
        asked.line.to_string()
    } else {
        let written = word(&p["line"]);
        match line_names::read(&written).code {
            "" => line_names::upgrade(&written),
            code => code.into(),
        }
    };
    let (team, formulas, only_overrun) = (word(&p["team"]), flag(&p["formulas"]), flag(&p["only_overrun"]));
    let (start, end) = span.days();
    let found = asked.source.works(&criteria, &Range { line: line.clone(), team: team.clone(), start, end, include_excluded: flag(&p["include_excluded"]) });

    let (mut columns, mut numeric) = heads(&WORKS);
    if formulas {
        columns.extend(named(&WORK_FORMULAS));
        numeric.resize(columns.len(), false);
    }
    let (mut rows, mut row_marks, mut diffs, mut overruns) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for s in &found.samples {
        let st = found.standard_for(s);
        let minutes = st.filter(|_| s.usable()).and_then(|st| st.minutes_for_sample(s));
        let diff = minutes.map(|v| s.work_minutes - v);
        let ratio = logic::overrun_ratio(st, s);
        if ratio.is_some() {
            overruns += 1;
        } else if only_overrun {
            continue;
        }
        diffs.extend(diff);
        let unknown = s.break_unknown();
        let mut row = vec![
            s.report_date.clone(), line_names::label(&s.line, ""), s.shift.clone(), s.team.clone(), s.worker.clone(), logic::operator_of(s, &asked.staff).0, s.lot_no.clone(), s.purpose_code.clone(), s.spec_no.clone(), s.size.clone(),
            g(s.packages), g(s.sheets), g(s.workers), g(s.work_minutes), g(s.stop_minutes), or(&s.break_range, if unknown { "(空)" } else { "" }).to_string(), num(minutes),
            diff.map_or_else(String::new, |v| format!("{v:+.1}")), ratio.map_or_else(String::new, |r| format!("大きく超過(標準の{r:.1}倍){}", if unknown { "・休憩の時刻が空" } else { "" })),
            num(s.per_package()), num(s.per_sheet()), s.excluded_reason(),
        ];
        if formulas {
            row.extend([logic::per_package_formula(s), logic::per_sheet_formula(s), logic::standard_minutes_formula(st, s), logic::diff_formula(s, minutes)]);
        }
        rows.push(row);
        row_marks.push(if ratio.is_some() { "over" } else { "" });
    }

    let all = || found.samples.iter().map(|s| s.work_minutes);
    let count = found.samples.len();
    let mut summary = vec![["件数".to_string(), format!("{count}件")]];
    let mut add = |name: &str, value: String| summary.push([name.into(), value]);
    if let Some(middle) = logic::median(all()) {
        let total = sum(all());
        for (name, v) in [("作業時間 合計", total), ("平均", total / count as f64), ("中央値", middle), ("最短", all().fold(f64::INFINITY, f64::min)), ("最長", all().fold(f64::NEG_INFINITY, f64::max))] {
            add(name, format!("{v:.0}分"));
        }
    }
    let own = Stat::of(found.samples.iter().filter(|s| s.usable()).map(Sample::per_package));
    if own.median.is_some() {
        add("この抽出の中央値(人分/梱包)", num(own.median));
    }
    if !diffs.is_empty() {
        add("標準との差 平均", format!("{:+.1}分", sum(diffs.iter().copied()) / diffs.len() as f64));
    }
    add("大きく超過", format!("{overruns}件"));

    // 条件(ライン・用途・仕様・サイズ)ごとの標準
    let kinds: HashMap<Key, Option<&Standard>> = found.samples.iter().map(|s| (s.key(""), found.standard_for(s))).collect();
    let of = &found.team;
    let mut standard = match kinds.values().next() {
        None => String::new(),
        Some(Some(st)) if kinds.len() == 1 => format!("この条件の標準({of}): {} 人分/梱包 ・ {} 人分/枚(件数 {}{})", num(st.per_package.median), num(st.per_sheet.median), st.count, if st.provisional() { "・仮" } else { "" }),
        Some(None) if kinds.len() == 1 => format!("この条件の標準({of})はまだありません(標準に数える作業が溜まると出ます)"),
        _ => {
            let missing = kinds.values().filter(|st| st.is_none()).count();
            format!("条件が {}通り あります ── 各行は、その行の条件の標準({of})と比べています{}", kinds.len(), if missing > 0 { format!("(標準がまだ無い条件: {missing}通り)") } else { String::new() })
        }
    };
    if !standard.is_empty() {
        standard += " ── 標準作業時間(分) = 標準(人分/梱包) × 梱包数 ÷ 作業人数";
    }

    let mut note = vec![line_or_all(&line), or(&team, TEAM_ALL).to_string(), criteria.describe()];
    note.extend(span.note());
    let table = Table {
        key: "works", title: "同条件の作業".into(), note: note.join(" / ") + if only_overrun { "・大きく超過だけ" } else { "" }, columns, numeric, rows, row_marks,
        empty: "この条件の作業はありません(期間・班・AND / OR を見直してみてください)".into(),
    };
    Ok(json!({
        "table": table.json(), "summary": summary, "standard": standard, "source": found.source, "warning": warnings([found.warning.clone(), asked.staff.warning()]),
        "condition": {
            "line": line, "line_label": line_names::label(&line, ""), "team": team, "join": if criteria.any { "or" } else { "and" }, "purpose_code": criteria.purpose_codes.join(","),
            "packing_spec_no": criteria.spec_nos.join(","), "size": criteria.sizes.join(","), "text": criteria.describe(),
        },
    }))
}

// ------------------------------------------------------------------ 梱包力
const POWER: [(&str, bool); 8] = [("梱包力", true), ("比べた作業(件)", true), ("対象の作業(件)", true), ("標準人分", true), ("実人分", true), ("差(人分・+は標準より多くかかった)", true), ("梱包数", true), ("1人1時間あたり梱包数", true)];
/// 横棒に出す数
const METERS: usize = 30;
const SCALE_MIN: f64 = 150.0;

/// 標準を 100 とした、梱包の速さ
pub fn power(given: &J) -> Done<J> {
    Ok(answer(power_view(&Asked::of(given))))
}

fn meter(p: &Power, group: &str, scale: f64) -> J {
    let label = iso_date(&p.order.0).filter(|_| logic::is_timeline(group)).map_or_else(|| p.label.clone(), |d| {
        let short = format!("{}/{}", d.month(), d.day());
        if group == "date" { short } else { format!("{short} {}", p.order.2) }
    });
    let Some(power) = p.power() else {
        return json!({"label": label, "value": "—", "width": 0.0, "hint": format!("{}: 標準と比べられる作業がありません(対象 {}件)", p.label, p.works), "muted": true});
    };
    let hint = format!("{}: 梱包力 {power:.0}({})\n{}\n比べた作業 {}/{}件{}", p.label, logic::power_meaning(Some(power)), p.formula(), p.compared, p.works,
                       p.packages_per_person_hour().map_or_else(String::new, |v| format!("・1人1時間 {v:.1}梱包")));
    json!({"label": label, "value": format!("{power:.0}"), "width": round(power.min(scale) / scale * 100.0, 1), "hint": hint, "muted": false})
}

fn power_view(asked: &Asked) -> Checked<J> {
    let p = asked.payload;
    let span = Span::of(p)?;
    let wanted = word(&p["group"]);
    let (group, group_label) = logic::POWER_GROUPS.into_iter().find(|(key, _)| *key == wanted).unwrap_or(logic::POWER_GROUPS[0]);
    let team = Some(word(&p["team"])).filter(|t| t != TEAM_ALL).unwrap_or_default();
    let formulas = flag(&p["formulas"]);
    let (start, end) = span.days();
    let found = asked.source.works(&criteria(&J::Null), &Range { line: asked.line.into(), start, end, ..Range::default() });
    let teams: BTreeSet<&str> = found.samples.iter().map(|s| s.team.as_str()).filter(|t| !t.is_empty()).collect();
    let samples = found.samples.iter().filter(|s| team.is_empty() || s.team == team);
    let (total, groups) = logic::packing_power(samples, |s| logic::standard_person_minutes(found.standard_for(s), s), group, &asked.staff);

    let (by_worker, by_staff) = (group == "worker", matches!(group, "worker" | "operator"));
    let (mut columns, mut numeric) = heads(&POWER);
    columns.insert(0, group_label.into());
    if by_worker {
        columns.insert(1, "オペレーター".into());
    }
    numeric.splice(0..0, vec![false; columns.len() - numeric.len()]);
    if formulas {
        columns.push("式: 梱包力".into());
        numeric.push(false);
    }
    let row = |p: &Power, kind: &str| {
        let some = |v: f64| (p.compared > 0).then_some(v);
        let mut row = vec![p.label.clone()];
        if by_worker {
            row.push(kind.into());
        }
        row.extend([p.power().map_or_else(String::new, |v| format!("{v:.0}")), p.compared.to_string(), p.works.to_string(), num(some(p.standard_pm)), num(some(p.actual_pm)),
                    some(p.actual_pm - p.standard_pm).map_or_else(String::new, |v| format!("{v:+.1}")), some(p.packages).map_or_else(String::new, g), num(p.packages_per_person_hour())]);
        if formulas {
            row.push(p.formula());
        }
        row
    };
    let mut rows: Vec<_> = groups.iter().map(|p| row(p, asked.staff.kind(&p.label).unwrap_or(operator::NO_KIND))).collect();
    if !groups.is_empty() {
        rows.push(row(&total, ""));
    }

    let more = groups.len().saturating_sub(METERS);
    let timeline = logic::is_timeline(group);
    let shown = if timeline { &groups[more..] } else { &groups[..groups.len() - more] };
    let top = shown.iter().filter_map(Power::power).fold(0.0, f64::max);
    let scale = SCALE_MIN.max((top / 50.0).ceil() * 50.0);
    let hero = match total.power() {
        None => ("—".into(), if total.works > 0 { "標準と比べられる作業がまだありません" } else { "この期間の作業はありません" }.to_string(), String::new()),
        Some(v) => (format!("{v:.0}"), logic::power_meaning(Some(v)), total.formula()),
    };
    let mut note = vec![line_or_all(asked.line), or(&team, TEAM_ALL).to_string(), format!("{group_label}ごと{}", if group == "operator" { format!("({})", operator::legend()) } else { String::new() })];
    note.extend(span.note());
    let table = Table {
        key: "power", title: format!("梱包力({group_label}ごと)"), note: note.join(" / "), columns, numeric, rows, row_marks: vec![],
        empty: "この期間に、標準と比べられる作業はありません(期間・ラインを見直してみてください)".into(),
    };
    Ok(json!({
        "hero": {"value": hero.0, "meaning": hero.1, "compared": format!("比べた作業 {}/{}件", total.compared, total.works), "formula": hero.2},
        "meter": shown.iter().map(|p| meter(p, group, scale)).collect::<Vec<_>>(), "scale": {"max": scale, "ref": round(logic::POWER_BASE / scale * 100.0, 1)}, "table": table.json(),
        "group": group, "group_label": group_label, "source": found.source, "warning": warnings([found.warning.clone(), if by_staff { asked.staff.warning() } else { String::new() }]), "teams": teams,
        "more": more, "more_note": if more > 0 { format!("ほか {more}件({})は下の表に", if timeline { "古いほう" } else { "下位" }) } else { String::new() },
    }))
}
