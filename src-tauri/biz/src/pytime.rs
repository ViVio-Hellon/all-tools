//! Python の `datetime.strptime` のうち、日付と時刻の数字だけの形(`%Y %m %d %H %M %S`)と、`fromisoformat`

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Weekday};

use crate::pynum::{digit, is_space, py_int};

/// 1つの欄に当てはまる字数の候補(Python が作る正規表現の、試す順)
fn widths(field: char, t: &[char]) -> Vec<usize> {
    let at = |i: usize| t.get(i).copied().unwrap_or('\0');
    let (a, b) = (at(0), at(1));
    let any = |c: char| digit(c).is_some();
    let tests: Vec<(usize, bool)> = match field {
        'Y' => vec![(4, t.len() >= 4 && t[..4].iter().all(|c| any(*c)))],
        'm' => vec![(2, a == '1' && ('0'..='2').contains(&b)), (2, a == '0' && ('1'..='9').contains(&b)), (1, ('1'..='9').contains(&a))],
        'd' => vec![(2, a == '3' && matches!(b, '0' | '1')), (2, matches!(a, '1' | '2') && any(b)), (2, a == '0' && ('1'..='9').contains(&b)),
                    (1, ('1'..='9').contains(&a)), (2, a == ' ' && ('1'..='9').contains(&b))],
        'H' => vec![(2, a == '2' && ('0'..='3').contains(&b)), (2, matches!(a, '0' | '1') && any(b)), (1, any(a))],
        'M' => vec![(2, ('0'..='5').contains(&a) && any(b)), (1, any(a))],
        _ => vec![(2, a == '6' && matches!(b, '0' | '1')), (2, ('0'..='5').contains(&a) && any(b)), (1, any(a))],
    };
    tests.into_iter().filter(|(_, ok)| *ok).map(|(n, _)| n).collect()
}

/// 当てはまったら、残りの字数。欄の値は `out` へ
fn walk(form: &[char], t: &[char], out: &mut Vec<(char, i64)>) -> Option<usize> {
    let Some(&c) = form.first() else {
        return Some(t.len());
    };
    if c == '%' {
        for n in widths(form[1], t) {
            let before = out.len();
            out.push((form[1], py_int(&t[..n].iter().collect::<String>())?));
            if let Some(left) = walk(&form[2..], &t[n..], out) {
                return Some(left);
            }
            out.truncate(before);
        }
        return None;
    }
    if c == ' ' {
        let run = t.iter().take_while(|c| is_space(**c)).count();
        return (1..=run).rev().find_map(|n| walk(&form[1..], &t[n..], out));
    }
    // 字は大文字と小文字を区別しない
    (t.first()?.eq_ignore_ascii_case(&c)).then(|| walk(&form[1..], &t[1..], out))?
}

/// 形が違う・無い日なら None
pub fn strptime(text: &str, form: &str) -> Option<NaiveDateTime> {
    let (t, form): (Vec<char>, Vec<char>) = (text.chars().collect(), form.chars().collect());
    let mut found = Vec::new();
    if walk(&form, &t, &mut found)? != 0 {
        return None;
    }
    let get = |k: char, default: i64| found.iter().find(|(c, _)| *c == k).map_or(default, |(_, v)| *v) as u32;
    let year = get('Y', 1900) as i32;
    NaiveDate::from_ymd_opt(year, get('m', 1), get('d', 1)).filter(|_| year > 0)?.and_hms_opt(get('H', 0), get('M', 0), get('S', 0))
}

/// 決まった字数の数字だけ
fn fixed(text: &str, n: usize) -> Option<u32> {
    (text.len() == n && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok())?
}

/// `date.fromisoformat(text)`。`2026-08-01` `20260801` `2026-W31-6` `2026W316` `2026-W31` `2026W31` だけ
pub fn iso_date(text: &str) -> Option<NaiveDate> {
    if !text.is_ascii() || !matches!(text.len(), 7 | 8 | 10) {
        return None;
    }
    let year = fixed(&text[..4], 4).filter(|y| *y > 0)? as i32;
    let (dash, rest) = text[4..].strip_prefix('-').map_or((false, &text[4..]), |r| (true, r));
    // 区切りは、両方に要るか、両方に無いか
    let split = |rest: &str, n: usize| -> Option<(u32, Option<u32>, usize)> {
        let (head, tail) = (rest.get(..n)?, rest.get(n..)?);
        let tail = if dash && !tail.is_empty() { tail.strip_prefix('-')? } else { tail };
        Some((fixed(head, 2)?, if tail.is_empty() { None } else { Some(fixed(tail, tail.len())?) }, tail.len()))
    };
    if let Some(week) = rest.strip_prefix('W') {
        let (week, day, width) = split(week, 2)?;
        let day = match (day, width) {
            (None, _) => Weekday::Mon,
            (Some(d @ 1..=7), 1) => Weekday::try_from(d as u8 - 1).ok()?,
            _ => return None,
        };
        return NaiveDate::from_isoywd_opt(year, week, day);
    }
    match split(rest, 2)? {
        (month, Some(day), 2) => NaiveDate::from_ymd_opt(year, month, day),
        _ => None,
    }
}

/// `datetime.fromisoformat(text)` のうち、月日の形の日付と、時差の無い時刻
pub fn iso_datetime(text: &str) -> Option<NaiveDateTime> {
    let n = if text.as_bytes().get(4) == Some(&b'-') { 10 } else { 8 };
    let day = iso_date(text.get(..n)?)?;
    let mut rest = text[n..].chars();
    if rest.next().is_none() {
        return Some(day.and_time(NaiveTime::MIN));
    }
    let clock = rest.as_str();
    let (clock, part) = clock.split_once(['.', ',']).map_or((clock, None), |(c, p)| (c, Some(p)));
    let parts: Vec<&str> = if clock.contains(':') { clock.split(':').collect() } else { (0..clock.len()).step_by(2).map(|i| clock.get(i..i + 2)).collect::<Option<_>>()? };
    let number = |i: usize| parts.get(i).map_or(Some(0), |p| fixed(p, 2));
    let micros = match part {
        None => 0,
        Some(p) if parts.len() == 3 && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => format!("{p:0<6}")[..6].parse().ok()?,
        Some(_) => return None,
    };
    (1..=3).contains(&parts.len()).then(|| day.and_hms_micro_opt(number(0)?, number(1)?, number(2)?, micros))?
}
