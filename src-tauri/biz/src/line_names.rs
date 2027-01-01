//! ラインの正規の呼び名と、前の呼び名(土5。元: `tools/nippou/nippou/logic/line_names.py`)

use crate::pynum::{digit, strip};
use crate::pystr::nfkc;

#[derive(Debug, PartialEq)]
pub struct LineName {
    pub official: &'static str,
    pub old: &'static str,
    /// ラインNO(1〜7)とセットで書く
    pub numbered: bool,
}

const fn line(official: &'static str, old: &'static str) -> LineName {
    LineName { official, old, numbered: false }
}

pub static DEFINITIONS: [LineName; 9] = [line("L-1", "L1"), line("LVC", "LVC"), line("HVC", "HVC"), line("機側", "LS"), line("NS1", "NS1"),
    line("AIM", "AIM"), line("トット", "TOT"), line("バランサー", "BALA"), LineName { official: "中板", old: "MARU", numbered: true }];
/// 日報のライン(選ぶ順)
pub const LINE_NAMES: [&str; 9] = ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板"];
pub const NUMBERS: [&str; 7] = ["1", "2", "3", "4", "5", "6", "7"];

/// 全角半角と前後の空白を揃える
pub fn same(text: &str) -> String {
    strip(&nfkc(text)).into()
}

pub fn by_official(text: &str) -> Option<&'static LineName> {
    let value = same(text);
    DEFINITIONS.iter().find(|d| d.official == value)
}

pub fn by_old(text: &str) -> Option<&'static LineName> {
    let value = same(text);
    DEFINITIONS.iter().find(|d| d.old == value)
}

/// 前の呼び名を正規へ。知らない名前はそのまま
pub fn upgrade(text: &str) -> String {
    by_old(text).or_else(|| by_official(text)).map_or(text, |d| d.official).into()
}

/// `ライン:番号` の、ラインだけを正規へ
pub fn upgrade_key(text: &str) -> String {
    match text.split_once(':') {
        Some((head, tail)) => format!("{}:{tail}", upgrade(head)),
        None => upgrade(text),
    }
}

/// 画面に出す名前
pub fn label(code: &str, number: &str) -> String {
    match DEFINITIONS.iter().find(|d| d.official == code).or_else(|| DEFINITIONS.iter().find(|d| d.old == code)) {
        None => code.into(),
        Some(d) if d.numbered => format!("{}{}", d.official, strip(number)),
        Some(d) => d.official.into(),
    }
}

/// 権限の欄の1語を読んだ結果。読めなければ `code` が空
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub code: &'static str,
    pub number: String,
    pub problem: String,
}

/// `中板3` を (中板, 3) に
fn inline(value: &str) -> Option<(&'static LineName, &str)> {
    let at = value.find(|c| digit(c).is_some())?;
    let (name, number) = value.split_at(at);
    let ok = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') && number.chars().all(|c| digit(c).is_some());
    by_official(name).filter(|d| ok && d.numbered).map(|d| (d, number))
}

pub fn read(text: &str) -> Reading {
    let value = same(text);
    let (found, given) = match (by_official(&value), inline(&value)) {
        (Some(d), _) => (d, ""),
        (None, Some(hit)) => hit,
        (None, None) => return Reading::default(),
    };
    let mut out = Reading { code: found.official, ..Default::default() };
    if !found.numbered {
        return out;
    }
    if given.is_empty() {
        out.problem = format!("{} はラインNO(1〜7)とセットで書いてください", found.official);
    } else if NUMBERS.contains(&given) {
        out.number = given.into();
    } else {
        out.problem = format!("{} のラインNO「{given}」は 1〜7 ではありません", found.official);
    }
    out
}

/// 正しい書き方が分かれば添える
pub fn hint(text: &str) -> String {
    let value = same(text);
    let upper = value.to_uppercase();
    let loosen = |t: &str| t.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_uppercase();
    let loose = loosen(&value);
    let found = DEFINITIONS.iter().find(|d| d.old == value).or_else(|| DEFINITIONS.iter().find(|d| d.old == upper))
        .or_else(|| DEFINITIONS.iter().find(|d| loose == loosen(d.official) || loose == d.old));
    found.map_or_else(String::new, |d| format!("正規は「{}」", d.official))
}

/// 書き間違いの説明。読める・関係の無い字なら空
pub fn check(text: &str) -> String {
    let (value, written) = (same(text), strip(text));
    if value.is_empty() {
        return String::new();
    }
    let found = read(&value);
    if !found.code.is_empty() {
        return found.problem;
    }
    let clue = hint(&value);
    if !clue.is_empty() {
        return format!("「{written}」は読みません({clue})");
    }
    DEFINITIONS.iter().find(|d| d.numbered && value.starts_with(d.official)).map_or_else(String::new, |d| {
        format!("「{written}」は読みません({0}は「{0}3」のようにラインNO を続けて書きます)", d.official)
    })
}
