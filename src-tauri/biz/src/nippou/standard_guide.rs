//! 「考え方と計算」の面の例(元: `presenters/standard_time.py` の `guide`)。数は、本物と同じ計算で出す

use serde_json::{json, Value as J};

use super::operator::{self, Staff};
use super::standard::{self as logic, Groups, Power, Sample, Standard, Stat, TEAM_ALL};
use super::store::Done;
use crate::pynum::format_g;

const WORKS: [(&str, f64); 4] = [("A", 60.0), ("A", 70.0), ("B", 80.0), ("B", 100.0)];
const PACKAGES: f64 = 4.0;
const WORKERS: f64 = 2.0;
const TROUBLE_MINUTES: f64 = 300.0;
const ESTIMATE: (u32, u32) = (6, 3);
/// (見出し, 標準, 梱包数)
const DIFFICULTY: [(&str, f64, f64); 2] = [("易しい条件(小さい板)", 20.0, 6.0), ("難しい条件(大きい板)", 40.0, 3.0)];
/// 例の名前と、その区分
const OPERATORS: [(&str, &str); 3] = [("Aさん", "AOP"), ("Bさん", "BOP"), ("Cさん", "BOP")];

fn example(team: &str, work_minutes: f64) -> Sample {
    Sample {
        report_date: "2026年9月1日".into(), line: "L-1".into(), shift: "1直".into(), page: 1, team: team.into(), purpose_code: "H176".into(), spec_no: "1P0001".into(), size: logic::normalize_size("8×1528×3053"),
        packages: PACKAGES, sheets: PACKAGES * 10.0, workers: WORKERS, work_minutes, ..Sample::default()
    }
}

fn fixed(value: Option<f64>, digits: usize) -> String {
    value.map_or_else(String::new, |v| format!("{v:.digits$}"))
}

fn for_all(works: &[Sample]) -> Standard {
    logic::standards(&Groups::of(works, |_| vec![TEAM_ALL.into()])).remove(0)
}

pub fn view() -> Done<J> {
    let works = WORKS.map(|(team, minutes)| example(team, minutes));
    let st = for_all(&works);
    let mut trouble = works.clone();
    trouble[3].work_minutes = TROUBLE_MINUTES;
    let hard = for_all(&trouble);
    let person_minutes = |st: &Standard, s: &Sample| logic::standard_person_minutes(Some(st), s);
    let (total, teams) = logic::packing_power(works.iter(), |s| person_minutes(&st, s), "team", &Staff::default());
    let power = |p: &Power| json!({"label": p.label, "standard_pm": fixed(Some(p.standard_pm), 0), "actual_pm": fixed(Some(p.actual_pm), 0), "power": fixed(p.power(), 0), "meaning": logic::power_meaning(p.power())});
    let difficulty = DIFFICULTY.map(|(label, per, packages)| {
        let s = Sample { packages, sheets: packages * 10.0, ..example("A", 60.0) };
        let own = Standard { key: s.key(TEAM_ALL), purpose_name: String::new(), count: 10, per_package: Stat { median: Some(per), ..Stat::default() }, per_sheet: Stat::default() };
        let mut p = Power::new(label);
        p.add(&s, person_minutes(&own, &s));
        json!({"label": label, "standard": fixed(Some(per), 1), "packages": format_g(packages, 6), "actual_pm": fixed(Some(p.actual_pm), 0), "per_hour": fixed(p.packages_per_person_hour(), 1),
               "standard_pm": fixed(Some(p.standard_pm), 0), "power": fixed(p.power(), 0)})
    });
    let base = || example("A", 60.0);
    let excluded = [
        Sample { purpose_code: String::new(), ..base() }, Sample { spec_no: String::new(), ..base() }, Sample { size: String::new(), ..base() }, Sample { workers: 0.0, ..base() }, Sample { work_minutes: 0.0, ..base() },
        Sample { packages: 0.0, sheets: 0.0, ..base() },
    ].map(|s| s.excluded_reason());
    let mut sorted: Vec<f64> = works.iter().filter_map(Sample::per_package).collect();
    sorted.sort_by(f64::total_cmp);
    let first = st.minutes_for_sample(&works[0]);
    Ok(json!({"view": {
        "operator_kinds": operator::KINDS.iter().zip(operator::MEANINGS).collect::<Vec<_>>(), "no_kind": operator::NO_KIND,
        "operator_example": {"workers": OPERATORS.map(|o| o.0).join(" "), "label": operator::composition(OPERATORS.iter().map(|o| Some(o.1))).0},
        "min_samples": logic::MIN_SAMPLES, "base": fixed(Some(logic::POWER_BASE), 0), "excluded": excluded, "packages": PACKAGES as i64, "workers": WORKERS as i64,
        "works": works.iter().enumerate().map(|(i, s)| json!({"no": i + 1, "team": s.team, "minutes": format_g(s.work_minutes, 6), "person_minutes": format_g(s.person_minutes(), 6), "per_package": fixed(s.per_package(), 1)})).collect::<Vec<_>>(),
        "sorted": sorted.iter().map(|v| fixed(Some(*v), 1)).collect::<Vec<_>>().join(" ・ "), "median": fixed(st.per_package.median, 1), "mean": fixed(st.per_package.mean, 2),
        "trouble_minutes": format_g(TROUBLE_MINUTES, 6), "trouble_per_package": fixed(trouble[3].per_package(), 1), "trouble_median": fixed(hard.per_package.median, 1), "trouble_mean": fixed(hard.per_package.mean, 2),
        "estimate_packages": ESTIMATE.0, "estimate_workers": ESTIMATE.1, "estimate": fixed(st.minutes_for(ESTIMATE.0.into(), ESTIMATE.1.into()), 0),
        "diff_first": first.map_or_else(String::new, |v| format!("{:+.0}", works[0].work_minutes - v)), "standard_first": fixed(first, 0), "standard_pm_one": fixed(st.per_package.median.map(|v| v * PACKAGES), 0),
        "teams": teams.iter().map(power).collect::<Vec<_>>(), "total": power(&total), "difficulty": difficulty,
    }}))
}
