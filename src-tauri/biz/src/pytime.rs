//! Python の `datetime.strptime` のうち、日付と時刻の数字だけの形(`%Y %m %d %H %M %S`)

use chrono::{NaiveDate, NaiveDateTime};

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
