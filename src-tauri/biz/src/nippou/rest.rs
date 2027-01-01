//! 休憩の時刻(「11:30〜12:30」)を読んで確かめる(元: `logic/break_time.py`)

use crate::pynum::{digit, format_g, is_space, py_float, strip};
use crate::pystr::nfkc;

const DAY: i64 = 24 * 60;

/// 休憩1つ。0時からの分
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Range {
    start: i64,
    end: i64,
}

impl Range {
    pub fn new(start: i64, end: i64) -> Self {
        Self { start, end }
    }
    pub fn start(self) -> i64 {
        self.start
    }
    pub fn minutes(self) -> i64 {
        let span = self.end - self.start;
        if span > 0 { span } else { span + DAY }
    }
    pub fn text(self) -> String {
        format!("{}〜{}", clock(self.start), clock(self.end))
    }
    /// 枠(行・直)の中に収まるか。日をまたぐので、前の日・次の日でも当ててみる
    pub fn inside(self, (start, end): (i64, i64)) -> bool {
        [0, DAY, -DAY].iter().any(|d| start <= self.start + d && self.start + d + self.minutes() <= end)
    }
    pub fn overlaps(self, other: Self) -> bool {
        [-DAY, 0, DAY].iter().any(|d| self.start.max(other.start + d) < (self.start + self.minutes()).min(other.start + d + other.minutes()))
    }
}

fn clock(minutes: i64) -> String {
    let m = minutes.rem_euclid(DAY);
    format!("{}:{:02}", m / 60, m % 60)
}

fn digits(text: &str) -> Option<(Vec<i64>, &str)> {
    let end = text.find(|c| digit(c).is_none()).unwrap_or(text.len());
    (end > 0).then(|| (text[..end].chars().filter_map(digit).map(i64::from).collect(), &text[end..]))
}

/// 頭の時刻1つ(`11:30` `11時30分` `1130`)と、残り
fn head(text: &str) -> Option<(i64, &str)> {
    let number = |d: &[i64]| d.iter().fold(0, |sum, n| sum * 10 + n);
    let (first, rest) = digits(text)?;
    let (hour, minute, rest) = match rest.trim_start_matches(is_space).strip_prefix([':', '時']) {
        Some(rest) if first.len() <= 2 => {
            let (minute, rest) = digits(rest.trim_start_matches(is_space)).filter(|(m, _)| m.len() <= 2)?;
            (number(&first), number(&minute), rest.trim_start_matches(is_space).strip_prefix('分').unwrap_or(rest))
        }
        _ if (3..=4).contains(&first.len()) => {
            let (h, m) = first.split_at(first.len() - 2);
            (number(h), number(m), rest)
        }
        _ => return None,
    };
    (minute < 60 && (hour < 24 || (hour == 24 && minute == 0))).then_some((hour % 24 * 60 + minute, rest))
}

fn one(text: &str) -> Option<Range> {
    let (start, rest) = head(strip(text))?;
    let rest = strip(rest);
    let rest = ["〜", "~", "-", "ー", "－", "から"].iter().find_map(|mark| rest.strip_prefix(mark))?;
    let (end, rest) = head(strip(rest))?;
    (strip(rest).is_empty() && start != end).then_some(Range { start, end })
}

/// 並べた休憩を読む。空なら空。**1つでも読めなければ `None`**
pub fn parse(text: &str) -> Option<Vec<Range>> {
    let folded = nfkc(text);
    if strip(&folded).is_empty() {
        return Some(Vec::new());
    }
    let found: Vec<Range> = folded.split(['、', ',', ';', '/', '\n']).filter(|p| !strip(p).is_empty()).map(one).collect::<Option<_>>()?;
    (!found.is_empty()).then_some(found)
}

fn join(ranges: &[Range], with: &str) -> String {
    ranges.iter().map(|r| r.text()).collect::<Vec<_>>().join(with)
}

/// そろえた書き方。読めなければ打ったまま
pub fn normalize(text: &str) -> String {
    match parse(text) {
        Some(found) if !found.is_empty() => join(&found, "、"),
        _ => strip(text).into(),
    }
}

/// 休憩を確かめる1行
#[derive(Default)]
pub struct Line {
    pub page: i64,
    pub row_no: i64,
    /// 開始の時・分、終了の時・分
    pub times: [String; 4],
    /// 停止の記号と分
    pub stops: Vec<(String, String)>,
    pub range: String,
}

/// 停止の記号が休憩「0」か
pub fn is_rest(code: &str) -> bool {
    strip(&nfkc(code).replace([' ', '\u{3000}'], "")) == "0"
}

impl Line {
    fn sum(&self, keep: impl Fn(&str) -> bool) -> f64 {
        crate::pynum::sum(self.stops.iter().filter(|(code, _)| keep(code)).map(|(_, m)| py_float(strip(&nfkc(m))).unwrap_or(0.0)))
    }
    /// 休憩に打った分
    pub fn minutes(&self) -> f64 {
        self.sum(is_rest)
    }
    fn span(&self) -> Option<(i64, i64)> {
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| crate::pynum::py_int(strip(&self.times[i])));
        let (start, end) = (a? * 60 + b?, c? * 60 + d?);
        Some((start, if end <= start { end + DAY } else { end }))
    }

    /// 直すところ(並びは Python と同じ)
    pub fn issues(&self, window: Option<(i64, i64)>, shift: &str, others: &[(String, Vec<Range>)]) -> Vec<String> {
        let text = strip(&self.range);
        if text.is_empty() {
            return Vec::new();
        }
        let Some(found) = parse(text) else {
            return vec![format!("「{text}」は時刻として読めません。11:30〜12:30 の形で書いてください(2つあれば「、」で並べる)")];
        };
        let mut out = Vec::new();
        let (total, typed) = (found.iter().map(|r| r.minutes()).sum::<i64>(), self.minutes());
        if !self.stops.iter().any(|(code, _)| is_rest(code)) {
            out.push("作業停止に休憩(0)が無いのに、休憩の時刻が書いてあります。休憩をやめたなら時刻を消してください".into());
        } else if (total as f64 - typed).abs() >= 1.0 {
            out.push(format!("時刻は {total} 分、作業停止の休憩は {} 分です", format_g(typed, 6)));
        }
        for (i, a) in found.iter().enumerate() {
            out.extend(found[i + 1..].iter().filter(|b| a.overlaps(**b)).map(|b| format!("{} と {} が重なっています", a.text(), b.text())));
        }
        let span = self.span();
        let outside: Vec<Range> = match window {
            Some(w) => found.iter().copied().filter(|r| !r.inside(w) && span.is_none_or(|s| !r.inside(s))).collect(),
            None => Vec::new(),
        };
        if let (Some((a, b)), false) = (window, outside.is_empty()) {
            out.push(format!("{} は{}({}〜{})の時間ではありません", join(&outside, "・"), if shift.is_empty() { "この直" } else { shift }, clock(a), clock(b)));
        }
        if let Some(span) = span {
            let over: Vec<Range> = found.iter().copied().filter(|r| !outside.contains(r) && !r.inside(span)).collect();
            if !over.is_empty() {
                out.push(format!("{} が、この行の作業時間({}〜{})の外にはみ出しています", join(&over, "・"), clock(span.0), clock(span.1)));
            }
            let (other, length) = (self.sum(|code| !strip(code).is_empty() && !is_rest(code)), span.1 - span.0);
            if other != 0.0 && total as f64 + other > length as f64 {
                out.push(format!("休憩 {total} 分とほかの停止 {} 分を足すと {} 分で、この行の作業時間 {length} 分に入りきりません。休憩とほかの停止が重なっていないか、時刻と分を見直してください", format_g(other, 6), format_g(total as f64 + other, 6)));
            }
        }
        for (label, theirs) in others {
            for a in &found {
                out.extend(theirs.iter().find(|b| a.overlaps(**b)).map(|hit| format!("{} が、{label}の休憩({})と重なっています", a.text(), hit.text())));
            }
        }
        out
    }
}

/// 「ほかの停止と足すと入りきらない」か(作業時間がマイナスと分かっている行では、重ねて言わない)
pub fn is_other_stops(message: &str) -> bool {
    message.starts_with("休憩 ")
}

/// 直の始まりから終わりまで(0時からの分)
pub fn shift_window(start: &str, end: &str) -> Option<(i64, i64)> {
    let (s, e) = (super::entry::times::hhmm(start)?, super::entry::times::hhmm(end)?);
    (s != e).then_some((s, if e > s { e } else { e + DAY }))
}

/// 直ぜんぶの行を確かめる。行ごとの、直すところ
pub fn shift_issues(lines: &[Line], window: Option<(i64, i64)>, shift: &str) -> Vec<Vec<String>> {
    let many = lines.iter().any(|l| l.page != lines[0].page);
    let label = |l: &Line| if many { format!("{}ページ {}行目", l.page, l.row_no) } else { format!("{}行目", l.row_no) };
    let ranges: Vec<Vec<Range>> = lines.iter().map(|l| parse(&l.range).unwrap_or_default()).collect();
    lines.iter().enumerate().map(|(i, line)| {
        let others: Vec<(String, Vec<Range>)> = (0..lines.len()).filter(|k| *k != i && !ranges[*k].is_empty()).map(|k| (label(&lines[k]), ranges[k].clone())).collect();
        line.issues(window, shift, &others)
    }).collect()
}
