//! 「共有へ保存」を押した記録(元: `presenters/push_log.py` `services/push_history.py` の読む所)

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use serde_json::{json, Value as J};

use super::agg::Table;
use super::lots::day_of;
use super::shared_reports::is_sqlite;
use super::shift::{ShiftRow, Times};
use super::store::{raw, Done, Store, HISTORY};
use super::summary::{day, first_file, to_chrono};
use super::text;
use crate::connection::{file_state, open_rw, OpenError};
use crate::pynum::{round, strip, Value};
use crate::pyos::file_name;
use crate::pytime::iso_datetime;
use crate::source_db::BUSY_TIMEOUT;

const TABLE: &str = "T_共有保存履歴";
const HANDED: &str = "直せないまま引き継いだ";
const REACHED: [&str; 2] = ["送れた", "送るもの無し"];
const AUTO: &str = "(自動確定)";
const AUTO_VIAS: [&str; 2] = ["残り5分の自動確定", "次の直の画面が拾って送った"];
const IN_SHIFT: &str = "直内";
const AFTER_SHIFT: &str = "直の後";
/// 点の縦の範囲(分)
const FLOOR: i64 = -240;
const CEIL: i64 = 120;
const SHIFTS: [(&str, &str, &str); 6] = [("1直", "cat-1", "circle"), ("2直", "cat-2", "square"), ("3直", "cat-3", "diamond"), ("日勤", "cat-4", "triangle"), ("4直", "cat-7", "circle"), ("5直", "cat-9", "square")];
/// (欄, 見出し, 数の列か)
const COLUMNS: [(&str, &str, bool); 15] = [
    ("pressed_at", "押した日時", false), ("report_date", "報告日", false), ("line", "ライン", false), ("shift", "直", false), ("worker", "担当者", false), ("result", "結果", false), ("pages", "ページ数", true), ("failed_pages", "送れなかったページ", true),
    ("timing", "直内か", false), ("after_end", "直の終わりとの差(分・マイナスは直内)", true), ("pressed_key", "押したときの直", false), ("pressed_by", "押した人", false), ("via", "通し方", false), ("detail", "理由", false), ("terminal", "端末", false),
];

/// 押した記録1行([`HISTORY`] の順)
struct Push([Value; 14]);

impl Push {
    fn get(&self, name: &str) -> &Value {
        HISTORY.iter().position(|(n, _)| *n == name).map_or(&Value::Null, |i| &self.0[i])
    }
    /// 字にして。空なら ""
    fn text(&self, name: &str) -> String {
        self.get(name).text_or_empty()
    }
    fn is_auto(&self) -> bool {
        strip(&self.text("pressed_by")) == AUTO || AUTO_VIAS.contains(&strip(&self.text("via")))
    }
    fn handed(&self) -> bool {
        self.text("result") == HANDED
    }
    /// 直の終わりとの差(分)。分からなければ `None`
    fn after_end(&self, times: &Times) -> Option<i64> {
        let ends = times.end_at(&self.get("shift").py_str(), day_of(&self.get("report_date").py_str())?)?;
        let pressed = iso_datetime(&self.get("pressed_at").py_str())?;
        Some(round((pressed - ends).num_microseconds()? as f64 / 1e6 / 60.0, 0) as i64)
    }
}

struct Readout {
    rows: Vec<Push>,
    source: String,
    warning: String,
}

fn shared_rows(path: &std::path::Path) -> Result<Vec<Push>, OpenError> {
    let conn = open_rw(path, false, None, BUSY_TIMEOUT)?;
    if conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?", [TABLE], |r| r.get::<_, i64>(0))? == 0 {
        return Ok(Vec::new());
    }
    let mut st = conn.prepare(&format!("SELECT * FROM \"{TABLE}\" ORDER BY rowid"))?;
    let at = HISTORY.map(|(_, name)| st.column_index(name).ok());
    let rows = st.query_map([], |r| {
        let mut out = [const { Value::Text(String::new()) }; 14];
        for (cell, i) in out.iter_mut().zip(at) {
            if let Some(i) = i {
                *cell = raw(r.get_ref(i)?);
            }
        }
        Ok(Push(out))
    })?.collect::<rusqlite::Result<_>>();
    Ok(rows?)
}

/// 手元と共有を合わせる。同じ記録は共有のほうを採る
fn read(given: &J, store: &Store) -> Done<Readout> {
    let local: Vec<Push> = store.push_history()?.into_iter().map(Push).collect();
    let (shown, place) = (text(&given["shared"], "shown"), first_file(&given["shared"]["places"]));
    let only = |rows, source: String, warning: String| Ok(Readout { rows, source, warning });
    if !is_sqlite(shown.as_ref()) {
        return only(local, "この端末の記録(書き先が Access のため共有には写していません)".into(), String::new());
    }
    match file_state(place) {
        Err(e) => return only(local, "この端末の記録だけ".into(), e.to_string()),
        Ok(false) => return only(local, format!("この端末の記録だけ(共有の {} がまだ無いため)", file_name(shown.as_ref())), String::new()),
        Ok(true) => {}
    }
    let shared = match shared_rows(place) {
        Err(e) => return only(local, "この端末の記録だけ".into(), format!("共有の {TABLE} を読めませんでした: {e}")),
        Ok(rows) => rows,
    };
    let have: HashSet<String> = shared.iter().map(|r| r.get("id").py_str()).collect();
    let mut rows = shared;
    rows.extend(local.into_iter().filter(|r| !have.contains(&r.get("id").py_str())));
    rows.sort_by_cached_key(|r| r.get("pressed_at").py_str());
    only(rows, format!("共有の {TABLE}(全端末) + この端末のまだ写していない行"), String::new())
}

fn timing(minutes: Option<i64>) -> &'static str {
    match minutes {
        None => "",
        Some(m) if m <= 0 => IN_SHIFT,
        Some(_) => AFTER_SHIFT,
    }
}

fn span_text(minutes: i64) -> String {
    let side = if minutes > 0 { "後" } else { "前" };
    let n = minutes.abs();
    let hours = n as f64 / 60.0;
    match n {
        0..=59 => format!("{n}分{side}"),
        60..=599 => format!("{hours:.1}時間{side}"),
        _ => format!("{hours:.0}時間{side}"),
    }
}

fn duration(minutes: i64) -> String {
    let (hours, rest) = (minutes / 60, minutes % 60);
    if minutes < 60 {
        format!("{minutes}分")
    } else if rest > 0 && hours < 10 {
        format!("{hours}時間{rest}分")
    } else {
        format!("{:.0}時間", minutes as f64 / 60.0)
    }
}

fn when_text(minutes: i64) -> String {
    match minutes {
        0 => "直の終わりちょうど(直内)".into(),
        m if m < 0 => format!("直の終わりの{}前(直内)", duration(-m)),
        m => format!("直が終わって{}後", duration(m)),
    }
}

fn shown_time(value: &str) -> String {
    iso_datetime(value).map_or_else(|| value.into(), |t: NaiveDateTime| t.format("%Y-%m-%d %H:%M:%S").to_string())
}

/// 期間に入った1行(報告日・記録・直の終わりとの差)
type Picked<'a> = (NaiveDate, &'a Push, Option<i64>);

fn chart(rows: &[&Picked], start: NaiveDate, end: NaiveDate, line: &str) -> J {
    let days: Vec<String> = start.iter_days().take_while(|d| *d <= end).map(|d| format!("{}/{}", d.month(), d.day())).collect();
    let (mut points, mut used, mut any_auto, mut low, mut high) = (Vec::new(), HashSet::new(), false, -60, 30);
    for (date, r, minutes) in rows {
        let Some(minutes) = *minutes else { continue };
        (low, high) = (low.min(minutes), high.max(minutes));
        let (shift, auto, clipped) = (r.get("shift").py_str(), r.is_auto(), !(FLOOR..=CEIL).contains(&minutes));
        let (_, mark, shape) = SHIFTS.into_iter().find(|s| s.0 == shift).unwrap_or(("", "cat-10", "circle"));
        let or = |name: &str, other: &str| Some(r.text(name)).filter(|t| !t.is_empty()).unwrap_or_else(|| other.into());
        let (who, verb) = if auto { (format!("自動で送った({})", or("via", AUTO)), "送った") } else { (format!("押した人 {}", or("pressed_by", "(不明)")), "押した") };
        let result = r.get("result").py_str();
        points.push(json!({
            "day": (*date - start).num_days(), "shift": shift, "mark": mark, "shape": shape, "minutes": minutes.clamp(FLOOR, CEIL), "actual": minutes, "clipped": clipped, "reached": REACHED.contains(&result.as_str()),
            "clip_label": if clipped { span_text(minutes) } else { String::new() }, "pressed_by": r.text("pressed_by"), "auto": auto,
            "tip": format!("{} {} {shift} / {result}\n{who} / その直の担当者 {}\n{verb} {} ・ {}", r.get("report_date").py_str(), r.get("line").py_str(), or("worker", "(未入力)"), shown_time(&r.get("pressed_at").py_str()), when_text(minutes)),
        }));
        any_auto |= auto;
        used.insert(shift);
    }
    json!({
        "days": days, "points": points, "y_min": low.max(FLOOR).div_euclid(30) * 30, "y_max": -(-high.min(CEIL)).div_euclid(30) * 30,
        "shifts": SHIFTS.iter().filter(|s| used.contains(s.0)).map(|(name, mark, shape)| json!({"name": name, "mark": mark, "shape": shape})).collect::<Vec<_>>(),
        "title": format!("直の終わりに対して、いつ押したか({line})"), "below": "直内に押した(ふつう)", "above": "直が終わってから押した", "empty": "この期間に押した記録はありません",
        "auto_note": if any_auto { "「(自動確定)」の点は残り5分の自動確定・次の直の画面の拾いで送ったもの(点に載せると出ます)" } else { "" },
    })
}

pub fn view(given: &J) -> Done<J> {
    let date = |name: &str| day(text(given, name)).map(to_chrono);
    let (start, end, line) = (date("start")?, date("end")?, text(given, "line"));
    let whose = if line.is_empty() { "全ライン" } else { line };
    let store = Store::open(first_file(&given["places"]))?;
    let (found, shifts): (Readout, Vec<ShiftRow>) = (read(given, &store)?, store.shift_rows()?);
    let mut times: HashMap<String, Times> = HashMap::new();
    let mut picked: Vec<Picked> = Vec::new();
    for r in &found.rows {
        let Some(date) = day_of(&r.get("report_date").py_str()).filter(|d| (start..=end).contains(d)) else { continue };
        let own = r.text("line");
        if !line.is_empty() && own != line {
            continue;
        }
        let minutes = if r.handed() { None } else { r.after_end(times.entry(own.clone()).or_insert_with(|| Times::of(&shifts, &own))) };
        picked.push((date, r, minutes));
    }
    let rows = picked.iter().map(|(_, r, minutes)| COLUMNS.iter().map(|(name, ..)| match *name {
        "after_end" => minutes.map_or_else(String::new, |m| format!("{m:+}")),
        "timing" => timing(*minutes).into(),
        "pressed_at" => shown_time(&r.get(name).py_str()),
        _ => match r.get(name) {
            Value::Null => String::new(),
            v => v.py_str(),
        },
    }).collect()).collect();

    let pushes = || picked.iter().map(|p| p.1).filter(|r| !r.handed());
    let at = |r: &Push| r.get("pressed_at").py_str();
    let mut counts: Vec<(String, usize)> = vec![("押した".into(), pushes().map(|r| (at(r), r.is_auto())).collect::<HashSet<_>>().len())];
    let auto = pushes().filter(|r| r.is_auto()).map(at).collect::<HashSet<_>>().len();
    if auto > 0 {
        counts.push(("うち自動".into(), auto));
    }
    counts.extend([(IN_SHIFT.into(), 0), (AFTER_SHIFT.into(), 0)]);
    for (_, r, minutes) in &picked {
        for name in [r.get("result").py_str(), timing(*minutes).into()] {
            match counts.iter_mut().find(|(n, _)| *n == name) {
                Some(c) => c.1 += 1,
                None if name.is_empty() => {}
                None => counts.push((name, 1)),
            }
        }
    }
    let plotted: Vec<&Picked> = picked.iter().filter(|p| !p.1.handed()).collect();
    let (columns, numeric) = COLUMNS.iter().map(|(_, name, number)| (name.to_string(), *number)).unzip();
    let table = Table { key: "push_log", title: "共有保存の履歴".into(), note: format!("{start} 〜 {end} / {whose}"), columns, numeric, rows, row_marks: vec![], empty: "この期間に「共有へ保存」を押した記録はありません".into() };
    Ok(json!({"view": {"table": table.json(), "chart": chart(&plotted, start, end, whose), "source": found.source, "warning": found.warning, "counts": counts, "line": whose, "start": start.to_string(), "end": end.to_string()}}))
}
