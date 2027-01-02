//! 案内表示の決まり(表の読み方・いつ・どこに出すか)。元: `portal/guide_notice.py`

use std::collections::{BTreeSet, HashMap};

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use serde_json::{json, Value as J};

use super::shared::Cells;
use crate::pyjson::{py_str, text_or_empty};
use crate::pynum::{py_float, py_int, strip};
use crate::pystr::{casefold, nfkc};
use crate::pytime::strptime;

pub const TABLE: &str = "案内表示";
pub const COLUMNS: [(&str, &str); 18] = [
    ("ID", "TEXT"), ("有効", "INTEGER"), ("ライン", "TEXT"), ("直", "TEXT"), ("曜日", "TEXT"), ("タイミング", "TEXT"), ("時刻", "TEXT"), ("分", "INTEGER"),
    ("表示文", "TEXT"), ("確認の文", "TEXT"), ("ボタン", "TEXT"), ("大きさ", "TEXT"), ("色", "TEXT"), ("名前を選ぶ", "INTEGER"), ("過ぎても出す", "INTEGER"),
    ("開始日", "TEXT"), ("終了日", "TEXT"), ("並び", "INTEGER"),
];
const START: &str = "直の始まり";
const AT: &str = "時刻";
const BEFORE_END: &str = "直の終わり前";
const TIMINGS: [&str; 3] = [START, AT, BEFORE_END];
pub const BUTTON: &str = "確認しました";
pub const LARGE: &str = "大";
pub const WARNING: &str = "警告";
const NIPPOU_LINES: [&str; 9] = ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板"];
pub const LINE_NAMES: [&str; 11] = ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板", "コイル", "大板小板"];
const DAY_LINES: [&str; 3] = ["トット", "バランサー", "中板"];
const SHIFT_NAMES: [&str; 4] = ["1直", "2直", "3直", "日勤"];
const MAIN_SHIFTS: [&str; 3] = ["1直", "2直", "3直"];
const WEEKDAYS: &str = "月火水木金土日";

/// 表を作ったときに入れておく行
pub fn first_row() -> Cells {
    let row = json!({"ID": "計量器の点検", "有効": 1, "ライン": "機側", "直": "2直", "曜日": "", "タイミング": START, "時刻": "", "分": null,
                     "表示文": "計量器の点検を行ってください", "確認の文": "点検済みですか？", "ボタン": "点検済み", "大きさ": LARGE, "色": "注意", "名前を選ぶ": 1, "過ぎても出す": 1,
                     "開始日": "", "終了日": "", "並び": 1});
    row.as_object().cloned().unwrap_or_default()
}

/// 列の説明と、選べる値
pub fn hint(name: &str) -> (&'static str, &'static [&'static str]) {
    match name {
        "ID" => ("案内の名前。押した記録に残ります(空なら行の番号)", &[]),
        "有効" => ("1 で出す・0 で出さない(空は出す)", &["1", "0"]),
        "ライン" => ("空なら全ライン。「機側,NS1」のように , で並べてもよい(中板 と書けば 中板1〜7 のどれでも)。アクセス権限の「PC名」を書けばその PC だけ(ラインが決まらない PC にも出る)", &[]),
        "直" => ("空なら 1直・2直・3直(日勤だけのライン トット・バランサー・中板 は日勤)。「2直」「1直,3直」「日勤」のように", &[]),
        "曜日" => ("空なら毎日。「月」「月,水,金」「平日」(月〜金)「土日」のように。報告日の曜日で見る(3直は始めた日 ── 月曜の3直は翌朝まで「月」)", &[]),
        "タイミング" => ("直の始まり(空も同じ。ただし「時刻」の欄が入っていれば時刻)/ 時刻(「時刻」の欄の時刻から)/ 直の終わり前(「分」の欄の分前から)", &["直の始まり", "時刻", "直の終わり前"]),
        "時刻" => ("タイミングが「時刻」(か空)のとき。14:30 の形。直を空にすれば、その時刻を含む直で1日1回", &[]),
        "分" => ("タイミングが「直の終わり前」のとき。終わりの何分前から", &[]),
        "表示文" => ("大きく出す文", &[]),
        "確認の文" => ("その下に出す問い(例: 点検済みですか？)", &[]),
        "ボタン" => ("押すボタンの字(空なら「確認しました」)", &[]),
        "大きさ" => ("大 = 画面いっぱい(空も同じ)/ 中 = 真ん中の窓 / 小 = 上の帯", &["大", "中", "小"]),
        "色" => ("注意 = 黄(空も同じ)/ 警告 = 赤 / 案内 = 青", &["注意", "警告", "案内"]),
        "名前を選ぶ" => ("1 で押す人の名前を選ばせる(空も同じ)・0 で選ばせない", &["1", "0"]),
        "過ぎても出す" => ("1 でその直に押されなければ、次に同じ直が始まるまであとの直で出す(空も同じ)・0 で出さない", &["1", "0"]),
        "開始日" => ("この日から出す(空ならずっと前から)。2026-11-09 の形", &[]),
        "終了日" => ("この日まで出す(空ならずっと先まで)。2026-11-09 の形", &[]),
        "並び" => ("いくつも当たったときに先に出す順(小さいほど先)", &[]),
        _ => ("", &[]),
    }
}

pub fn text(v: Option<&J>) -> String {
    v.filter(|v| !v.is_null()).map_or_else(String::new, |v| norm(&py_str(v)))
}
/// 全角半角と前後の空白を揃える
pub fn norm(text: &str) -> String {
    strip(&nfkc(text)).into()
}

/// 並べて書いた欄を、1つずつに(重なりは1つ)
fn list(v: Option<&J>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for part in text(v).split(['、', '・', '/', ';', ' ', ',']).map(strip).filter(|p| !p.is_empty()) {
        if !out.iter().any(|o| o == part) {
            out.push(part.into());
        }
    }
    out
}

pub fn flag(v: Option<&J>, usual: bool) -> bool {
    let t = text(v);
    if t.is_empty() { usual } else { !["0", "いいえ", "無効", "false", "False", "×", "なし"].contains(&t.as_str()) }
}

fn int(v: Option<&J>) -> Option<i64> {
    py_float(&text(v)).filter(|f| f.is_finite()).map(|f| f as i64)
}

fn time(v: Option<&J>) -> Option<NaiveTime> {
    let t = text(v).replace('時', ":").replace('分', "");
    let (hour, minute) = t.split_once(':').unwrap_or((&t, ""));
    let part = |t: &str| py_int(t).and_then(|n| u32::try_from(n).ok());
    NaiveTime::from_hms_opt(part(hour)?, if minute.is_empty() { 0 } else { part(minute)? }, 0)
}

fn date(v: Option<&J>) -> Option<NaiveDate> {
    let t = text(v).replace(['/', '.'], "-");
    if t.is_empty() {
        return None;
    }
    let found = strptime(crate::pystr::head(&t, 10), "%Y-%m-%d").or_else(|| strptime(&t, "%Y年%m月%d日"));
    found.map(|d| d.date())
}

/// 曜日の番号(月=0)。空なら空の組。読めなければ `None`
fn weekdays(v: Option<&J>) -> Option<BTreeSet<usize>> {
    let day = |t: &str| WEEKDAYS.find(t).filter(|_| !t.is_empty()).map(|i| i / '月'.len_utf8());
    let mut out = BTreeSet::new();
    for part in list(v) {
        let part = part.replace("曜日", "").replace('曜', "");
        match part.as_str() {
            "平日" => out.extend(0..5),
            "土日" => out.extend(5..7),
            "毎日" => out.extend(0..7),
            _ => match ['～', '~', '-', '〜'].iter().find_map(|s| part.split_once(*s)) {
                Some((a, b)) => {
                    let (i, j) = (day(a)?, day(b)?);
                    if i <= j { out.extend(i..=j) } else { out.extend((i..7).chain(0..=j)) }
                }
                None if part.is_empty() => return None,
                None => for c in part.chars() {
                    out.insert(day(&c.to_string())?);
                }
            },
        }
    }
    Some(out)
}

fn shift_name(name: &str) -> String {
    let name = norm(name);
    if !name.is_empty() && name.chars().all(char::is_numeric) { format!("{name}直") } else { name }
}

fn numbered(text: &str) -> bool {
    text.strip_prefix("中板").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn family(line: &str) -> String {
    let t = norm(line);
    if numbered(&t) { "中板".into() } else { t }
}

pub fn is_line_name(line: &str) -> bool {
    let t = norm(line);
    LINE_NAMES.contains(&t.as_str()) || numbered(&t)
}

pub fn of_nippou(line: &str) -> bool {
    NIPPOU_LINES.contains(&family(line).as_str())
}

fn pc_key(t: &str) -> String {
    casefold(&norm(t))
}

fn bad_lines(v: Option<&J>, pcs: &[String]) -> Vec<String> {
    list(v).into_iter().filter(|p| !is_line_name(p) && !pcs.iter().any(|n| pc_key(n) == pc_key(p))).collect()
}

fn bad_shifts(v: Option<&J>) -> Vec<String> {
    list(v).into_iter().filter(|p| !SHIFT_NAMES.contains(&shift_name(p).as_str())).collect()
}

/// 画面で入れた値の間違い(無ければ空)
pub fn problem_of(values: &Cells, pcs: &[String]) -> String {
    for (name, v) in values {
        let (t, v) = (text(Some(v)), Some(v));
        if t.is_empty() {
            continue;
        }
        let (about, choices) = hint(name);
        if !choices.is_empty() && !choices.contains(&t.as_str()) {
            return format!("「{name}」は {} のどれかで入れてください({about})。", choices.join(" ・ "));
        }
        match name.as_str() {
            "時刻" if time(v).is_none() => return "「時刻」は 14:30 のように 時:分 で入れてください。".into(),
            "時刻" if text(values.get("タイミング")) == START => {
                return "時刻が入っているのに、タイミングが「直の始まり」です。時刻に出すならタイミングを「時刻」にしてください(空でも時刻で出します)。".into();
            }
            "開始日" | "終了日" if date(v).is_none() => return format!("「{name}」は 2026-11-09 の形で入れてください。"),
            "曜日" if weekdays(v).is_none() => {
                return "「曜日」は 月 火 水 木 金 土 日 を , で並べるか、平日・土日・毎日 で入れてください(例: 月,水,金)。".into();
            }
            "分" | "並び" if int(v).is_none() => return format!("「{name}」は数で入れてください。"),
            "ライン" if !bad_lines(v, pcs).is_empty() => {
                return format!("「ライン」の {} はライン名としても、アクセス権限の表の PC 名としても読めません。{}(中板は 中板 か 中板3)か、アクセス権限の「PC名」の欄の名前で\
                                入れてください(複数は , で並べる)。書き間違えると、その案内は黙って出ません。", bad_lines(v, pcs).join("・"), LINE_NAMES.join("・"));
            }
            "直" if !bad_shifts(v).is_empty() => {
                return format!("「直」の {} は使えません。{} のどれかで入れてください(4直・5直の案内はまだ出せません)。", bad_shifts(v).join("・"), SHIFT_NAMES.join("・"));
            }
            _ => {}
        }
    }
    String::new()
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub id: String,
    pub text: String,
    pub question: String,
    pub button: String,
    pub lines: Vec<String>,
    pub shifts: Vec<String>,
    pub weekdays: BTreeSet<usize>,
    pub timing: String,
    pub at: Option<NaiveTime>,
    pub minutes: Option<i64>,
    pub size: String,
    pub color: String,
    pub pick_worker: bool,
    pub carry: bool,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub order: i64,
    pub problems: Vec<String>,
}

impl Notice {
    /// 表に無い案内(いつも大きく、名前を選ぶ)
    pub fn plain(id: &str, text: &str) -> Self {
        Self { id: id.into(), text: text.into(), question: String::new(), button: BUTTON.into(), lines: vec![], shifts: vec![], weekdays: BTreeSet::new(), timing: START.into(),
               at: None, minutes: None, size: LARGE.into(), color: "注意".into(), pick_worker: true, carry: true, start: None, end: None, order: 0, problems: vec![] }
    }

    pub fn to_json(&self) -> J {
        json!({"id": self.id, "text": self.text, "question": self.question, "button": self.button, "size": self.size, "color": self.color, "pick_worker": self.pick_worker})
    }

    fn shifts_of(&self, line: &str) -> Vec<&str> {
        if !self.shifts.is_empty() {
            self.shifts.iter().map(String::as_str).collect()
        } else if is_day_line(line) {
            vec!["日勤"]
        } else {
            MAIN_SHIFTS.to_vec()
        }
    }
}

fn is_day_line(line: &str) -> bool {
    DAY_LINES.contains(&family(line).as_str())
}

/// 出す行だけ(「有効」が 0 の行は除く)
pub fn parse(rows: &[Cells], pcs: &[String]) -> Vec<Notice> {
    rows.iter().enumerate().filter_map(|(i, row)| one_notice(i + 1, row, pcs)).collect()
}

fn one_notice(number: usize, row: &Cells, pcs: &[String]) -> Option<Notice> {
    let row: HashMap<String, &J> = row.iter().map(|(k, v)| (norm(k), v)).collect();
    let get = |name: &str| row.get(name).copied();
    if !flag(get("有効"), true) {
        return None;
    }
    let plain = |name: &str| strip(&get(name).map_or_else(String::new, text_or_empty)).to_string();
    let or = |name: &str, usual: &str| Some(text(get(name))).filter(|t| !t.is_empty()).unwrap_or_else(|| usual.into());
    let among = |name: &str, all: [&'static str; 3]| { let t = or(name, ""); all.into_iter().find(|a| *a == t).unwrap_or(all[0]).to_string() };
    let mut problems: Vec<String> = vec![];
    let words = plain("表示文");
    if words.is_empty() {
        problems.push("表示文が空です".into());
    }
    let at = time(get(AT));
    let timing = or("タイミング", if at.is_some() { AT } else { START });
    if !TIMINGS.contains(&timing.as_str()) {
        problems.push(format!("タイミング「{timing}」は使えません({})", TIMINGS.join(" / ")));
    }
    if timing == START && at.is_some() {
        problems.push("時刻が入っているのに、タイミングが「直の始まり」です(時刻に出すならタイミングを「時刻」か空に)".into());
    }
    let minutes = int(get("分"));
    if timing == AT && at.is_none() {
        problems.push("タイミングが「時刻」なのに、時刻が 14:30 の形で入っていません".into());
    }
    if timing == BEFORE_END && minutes.is_none_or(|m| m < 0) {
        problems.push("タイミングが「直の終わり前」なのに、分が入っていません".into());
    }
    let days = weekdays(get("曜日"));
    if days.is_none() {
        problems.push("曜日が読めません(月,水,金 / 平日 / 土日 の形)".into());
    }
    let (start, end) = (date(get("開始日")), date(get("終了日")));
    for (name, d) in [("開始日", start), ("終了日", end)] {
        if d.is_none() && !text(get(name)).is_empty() {
            problems.push(format!("{name}が 2026-11-09 の形ではありません"));
        }
    }
    let bad = bad_lines(get("ライン"), pcs);
    if !bad.is_empty() {
        problems.push(format!("ライン「{}」はライン名でもアクセス権限の PC 名でもありません({}。中板は 中板3 も)", bad.join("・"), LINE_NAMES.join("・")));
    }
    let bad = bad_shifts(get("直"));
    if !bad.is_empty() {
        problems.push(format!("直「{}」は使えません({})", bad.join("・"), SHIFT_NAMES.join("・")));
    }
    Some(Notice {
        id: or("ID", &format!("{number}行目")), text: words, question: plain("確認の文"), button: or("ボタン", BUTTON), lines: list(get("ライン")),
        shifts: list(get("直")).iter().map(|s| shift_name(s)).collect(), weekdays: days.unwrap_or_default(), timing, at, minutes,
        size: among("大きさ", [LARGE, "中", "小"]), color: among("色", ["注意", WARNING, "案内"]), pick_worker: flag(get("名前を選ぶ"), true),
        carry: flag(get("過ぎても出す"), true), start, end, order: int(get("並び")).unwrap_or(0), problems,
    })
}

/// 1つの直(報告日と、始まり・終わり)
#[derive(Debug, Clone)]
pub struct Slot {
    pub report_date: String,
    pub business: NaiveDate,
    pub shift: &'static str,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
}

impl Slot {
    pub fn holds(&self, now: NaiveDateTime) -> bool {
        self.start <= now && now < self.end
    }

    pub fn key(&self, notice: &str) -> Key {
        (notice.into(), self.report_date.clone(), self.shift.into())
    }
}

/// 押した記録の見分け(案内, 報告日, 直)
pub type Key = (String, String, String);
pub type Since = HashMap<String, NaiveDateTime>;

fn for_me(n: &Notice, line: &str, pc: &str) -> bool {
    if n.lines.is_empty() {
        return !line.is_empty();
    }
    let kin = family(line);
    (!line.is_empty() && n.lines.iter().any(|l| l == line || *l == kin)) || (!pc_key(pc).is_empty() && n.lines.iter().any(|l| pc_key(l) == pc_key(pc)))
}

fn applies(n: &Notice, line: &str, slot: &Slot, pc: &str) -> bool {
    n.problems.is_empty() && for_me(n, line, pc) && n.shifts_of(line).contains(&slot.shift)
        && (n.weekdays.is_empty() || n.weekdays.contains(&(slot.business.weekday().num_days_from_monday() as usize)))
        && n.start.is_none_or(|d| slot.business >= d) && n.end.is_none_or(|d| slot.business <= d)
}

/// その直で、いつから出すか
fn point(n: &Notice, slot: &Slot) -> NaiveDateTime {
    match (n.timing.as_str(), n.at, n.minutes) {
        (AT, Some(at), _) => {
            let when = slot.start.date().and_time(at);
            if when < slot.start { when + Duration::days(1) } else { when }
        }
        (BEFORE_END, _, Some(minutes)) => slot.end - Duration::try_minutes(minutes).unwrap_or_default(),
        _ => slot.start,
    }
}

/// いま出すもの
#[derive(Debug, Clone)]
pub struct Hit {
    pub notice: Notice,
    pub slot: Slot,
    /// 前の直で押されていない分
    pub carried: bool,
}

fn known(n: &Notice, slot: &Slot, since: &Since) -> bool {
    since.get(&n.id).is_none_or(|first| *first < slot.end)
}

pub fn due_all(notices: &[Notice], line: &str, now: NaiveDateTime, slots: &[Slot], done: &dyn Fn(&Key) -> bool, since: &Since, pc: &str) -> Vec<Hit> {
    let mut hits = vec![];
    for n in notices {
        let mine: Vec<&Slot> = slots.iter().filter(|s| applies(n, line, s, pc)).collect();
        // 同じ始まりが2つなら、先のほう(Python の `max`)
        let now_in = mine.iter().filter(|s| s.holds(now)).fold(None::<&Slot>, |best, s| if best.is_none_or(|b| s.start > b.start) { Some(s) } else { best });
        if let Some(slot) = now_in {
            if point(n, slot) <= now && !done(&slot.key(&n.id)) {
                hits.push(Hit { notice: n.clone(), slot: slot.clone(), carried: false });
            }
            continue;
        }
        if !n.carry || n.shifts.is_empty() {
            continue;
        }
        let past = mine.into_iter().filter(|s| s.end <= now && known(n, s, since)).max_by_key(|s| s.start);
        if let Some(slot) = past.filter(|s| !done(&s.key(&n.id))) {
            hits.push(Hit { notice: n.clone(), slot: slot.clone(), carried: true });
        }
    }
    hits.sort_by(|a, b| (!a.carried, a.notice.order, a.slot.start, &a.notice.id).cmp(&(!b.carried, b.notice.order, b.slot.start, &b.notice.id)));
    hits
}

/// 出るはずだった案内と直(新しい順)
pub fn windows<'a>(notices: &'a [Notice], line: &str, now: NaiveDateTime, slots: &'a [Slot], since: &Since, pc: &str) -> Vec<(&'a Notice, &'a Slot)> {
    let mut out: Vec<_> = slots.iter().flat_map(|s| notices.iter().map(move |n| (n, s)))
        .filter(|(n, s)| applies(n, line, s, pc) && s.start <= now && point(n, s) <= now && known(n, s, since)).collect();
    // `sorted(…, reverse=True)` は、同じ順のものの並びを変えない
    out.sort_by_key(|w| std::cmp::Reverse((w.1.start, w.0.order)));
    out
}

/// 直の時間(並びは 1直・2直・3直・日勤)
pub type Spans = [(&'static str, NaiveTime, NaiveTime); 4];

pub fn usual_times() -> Spans {
    let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default();
    [("1直", t(7, 0), t(15, 0)), ("2直", t(15, 0), t(22, 50)), ("3直", t(22, 50), t(7, 0)), ("日勤", t(7, 0), t(17, 0))]
}

/// 伝送用ファイルの「時間用」から。対象ラインの付いた行は、そのラインだけ(全体の行より後に効く)
pub fn shift_times(rows: &[Cells], line: &str) -> Spans {
    let (mut common, mut mine) = (vec![], vec![]);
    let me = norm(line);
    for row in rows {
        let row: HashMap<String, &J> = row.iter().map(|(k, v)| (norm(k), v)).collect();
        let targets: Vec<String> = text(row.get("対象ライン").copied()).split(['、', ',', '/', ' ']).map(strip).filter(|p| !p.is_empty()).map(|p| match p {
            "LS" => "機側", "L1" => "L-1", "TOT" => "トット", "BALA" => "バランサー", "MARU" => "中板",
            other => other,
        }.to_string()).collect();
        if targets.is_empty() {
            common.push(row);
        } else if !line.is_empty() && targets.iter().any(|t| *t == me || t == me.trim_end_matches(|c: char| c.is_ascii_digit())) {
            mine.push(row);
        }
    }
    let mut out = usual_times();
    for row in common.iter().chain(&mine) {
        let get = |name: &str| row.get(name).copied();
        let at = match text(get("直")).as_str() {
            "1" => 0,
            "2" => 1,
            "3" => 2,
            "昼" => 3,
            _ => continue,
        };
        if let (Some(start), Some(end)) = (time(get("開始")), time(get("終了"))) {
            (out[at].1, out[at].2) = (start, end);
        }
    }
    out
}

/// 時刻が、書いた直のどれにも入っていないとき
pub fn time_outside(n: &Notice, times: &Spans) -> String {
    let Some(at) = n.at.filter(|_| n.timing == AT && !n.shifts.is_empty()) else { return String::new() };
    let minute = |t: NaiveTime| (t.hour() * 60 + t.minute()) as i32;
    for shift in &n.shifts {
        let Some((_, start, end)) = times.iter().find(|t| t.0 == shift) else { return String::new() };
        let (start, end) = (minute(*start), minute(*end));
        if (minute(at) - start).rem_euclid(1440) < (end - start).rem_euclid(1440) || start == end {
            return String::new();
        }
    }
    let mut names = n.shifts.clone();
    names.sort();
    format!("時刻 {} は {} の中にありません(その直の中では出ません)。時刻を含む直にするか、直を空にしてください", at.format("%H:%M"), names.join("・"))
}

/// 前後の日の直を並べる
pub fn slots(times: &Spans, now: NaiveDateTime, back: i64, ahead: i64) -> Vec<Slot> {
    (-back..=ahead).flat_map(|offset| {
        let day = now.date() + Duration::days(offset);
        times.iter().map(move |(shift, start, end)| {
            let (start, mut end) = (day.and_time(*start), day.and_time(*end));
            if end <= start {
                end += Duration::days(1);
            }
            Slot { report_date: format!("{}年{}月{}日", day.year(), day.month(), day.day()), business: day, shift, start, end }
        })
    }).collect()
}

/// いまの直(日勤だけのラインは日勤)。決まらなければ空
pub fn now_shift(times: &Spans, now: NaiveDateTime, line: &str) -> &'static str {
    let day = is_day_line(line);
    slots(times, now, 1, 0).iter().find(|s| (s.shift == "日勤") == day && s.holds(now)).map_or("", |s| s.shift)
}

/// 記録のファイルを見る月
pub fn months(slots: &[Slot], now: NaiveDateTime) -> BTreeSet<String> {
    slots.iter().map(|s| s.business).chain([now.date()]).map(|d| d.format("%Y-%m").to_string()).collect()
}
