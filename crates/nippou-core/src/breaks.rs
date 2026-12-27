//! 休憩の時刻「11:30〜12:30」の書き方を揃える
//!
//! シートには欄がありません。日報の画面で打った明細を部品へ渡すときに使います。

use unicode_normalization::UnicodeNormalization;

use crate::text::{digit, strip};

/// 揃えた書き方。**1つでも読めなければ、打ったまま**(黙って消さない)
pub(crate) fn normalize(text: &str) -> String {
    let folded: String = text.nfkc().collect();
    let pieces: Vec<&str> = folded
        .split(['、', ',', ';', '/', '\n'])
        .map(strip)
        .filter(|piece| !piece.is_empty())
        .collect();
    match pieces
        .iter()
        .map(|piece| range(piece))
        .collect::<Option<Vec<_>>>()
    {
        Some(ranges) if !ranges.is_empty() => ranges.join("、"),
        _ => strip(text).to_string(),
    }
}

fn range(text: &str) -> Option<String> {
    let (start, rest) = clock(text)?;
    let rest = strip(rest);
    let rest = ["〜", "~", "-", "ー", "－", "から"]
        .iter()
        .find_map(|mark| rest.strip_prefix(mark))?;
    let (end, rest) = clock(strip(rest))?;
    if !strip(rest).is_empty() || start == end {
        return None;
    }
    let shown = |minutes: u32| format!("{}:{:02}", minutes / 60, minutes % 60);
    Some(format!("{}〜{}", shown(start), shown(end)))
}

/// 頭の時刻1つ(`11:30` `11時30分` `1130`)。戻りは (0時からの分, 残り)
fn clock(text: &str) -> Option<(u32, &str)> {
    let (first, rest) = digits(text)?;
    let after = strip_start(rest);
    let (hour, minute, rest) = match after.strip_prefix([':', '時']) {
        Some(rest) if first.len() <= 2 => {
            let (minute, rest) = digits(strip_start(rest))?;
            if minute.len() > 2 {
                return None;
            }
            (
                number(&first),
                number(&minute),
                strip_start(rest).strip_prefix('分').unwrap_or(rest),
            )
        }
        _ if (3..=4).contains(&first.len()) => {
            let at = first.len() - 2;
            (number(&first[..at]), number(&first[at..]), rest)
        }
        _ => return None,
    };
    let ok = minute < 60 && (hour < 24 || (hour == 24 && minute == 0));
    ok.then_some((hour % 24 * 60 + minute, rest))
}

fn strip_start(text: &str) -> &str {
    text.trim_start_matches(crate::text::is_space)
}

fn digits(text: &str) -> Option<(Vec<u32>, &str)> {
    let end = text.find(|ch| digit(ch).is_none()).unwrap_or(text.len());
    let found: Vec<u32> = text[..end].chars().filter_map(digit).collect();
    (!found.is_empty()).then_some((found, &text[end..]))
}

fn number(digits: &[u32]) -> u32 {
    digits.iter().fold(0, |total, one| total * 10 + one)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右側は、日報の `break_time.normalize` を動かして取ったもの
    #[test]
    fn 書き方を揃える() {
        for (text, want) in [
            ("11:30〜12:30", "11:30〜12:30"),
            ("11:30~12:30", "11:30〜12:30"),
            ("1130-1230", "11:30〜12:30"),
            ("930-1000", "9:30〜10:00"),
            ("11時30分〜12時30分", "11:30〜12:30"),
            ("11時30分から12時30分", "11:30〜12:30"),
            ("１１：３０～１２：３０", "11:30〜12:30"),
            ("10:00〜10:10,12:00〜12:50", "10:00〜10:10、12:00〜12:50"),
            ("10:00-10:10 / 12:00-12:50 、", "10:00〜10:10、12:00〜12:50"),
            ("23:30〜24:00", "23:30〜0:00"),
            (" 7 : 5 ー 8 : 0 ", "7:05〜8:00"),
            ("昼", "昼"),
            (" 25:00〜26:00 ", "25:00〜26:00"),
            ("11:30", "11:30"),
            ("11:30〜11:30", "11:30〜11:30"),
            ("11:30〜12:30、昼", "11:30〜12:30、昼"),
            ("11:300〜12:30", "11:300〜12:30"),
            ("113〜12", "113〜12"),
            ("24:01〜1:00", "24:01〜1:00"),
            ("", ""),
        ] {
            assert_eq!(normalize(text), want, "{text}");
        }
    }
}
