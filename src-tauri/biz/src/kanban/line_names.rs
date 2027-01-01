//! アクセス権限の表に書くライン名と、看板のライン(元: `kanban/line_names.py`)。
//!
//! 正規の呼び名だけを読む。揃えるのは文字の幅と前後の空白だけ。日報のライン分け(`crate::line_names`)とは違う

use super::lines::line_info;
use crate::line_names::same;
use crate::pynum::strip;

#[derive(Debug, PartialEq)]
pub struct LineName {
    pub official: &'static str,
    /// このツールのライン(`看板_<code>`)
    pub code: &'static str,
}

const fn line(official: &'static str, code: &'static str) -> LineName {
    LineName { official, code }
}

/// トットとバランサーは、同じ看板を使う
pub static DEFINITIONS: [LineName; 9] = [line("L-1", "L1"), line("LVC", "LVC"), line("HVC", "HVC"), line("機側", "LS"), line("AIM", "AIM"), line("コイル", "コイル"),
    line("トット", "大板小板"), line("バランサー", "大板小板"), line("NS1", "NS1")];

pub fn by_official(text: &str) -> Option<&'static LineName> {
    let value = same(text);
    DEFINITIONS.iter().find(|d| d.official == value)
}

/// このツールに、そのラインの看板があるか
pub fn supported(d: &LineName) -> bool {
    line_info(d.code).is_some()
}

fn of_code(code: &str) -> Vec<&'static LineName> {
    DEFINITIONS.iter().filter(|d| d.code == code).collect()
}

fn loose(text: &str) -> String {
    same(text).chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_uppercase()
}

/// 読まなかった呼び名に添える、正規の書き方。分からなければ空
pub fn hint(text: &str) -> String {
    let value = same(text);
    let mut found = of_code(&value);
    if found.is_empty() {
        found = of_code(&value.to_uppercase());
    }
    if found.is_empty() {
        let plain = loose(&value);
        if let Some(d) = DEFINITIONS.iter().find(|d| !plain.is_empty() && (plain == loose(d.official) || plain == loose(d.code))) {
            found = if loose(d.official) == plain { vec![d] } else { of_code(d.code) };
        }
    }
    let names: Vec<&str> = found.iter().map(|d| d.official).filter(|o| *o != value).collect();
    if names.is_empty() || names.len() != found.len() { String::new() } else { format!("正規は「{}」", names.join("」か「")) }
}

/// ラインのつもりで書いたのに読めない字なら、そのわけ
pub fn check(text: &str) -> String {
    let value = same(text);
    if value.is_empty() || by_official(&value).is_some() {
        return String::new();
    }
    let clue = hint(&value);
    if clue.is_empty() { clue } else { format!("「{}」は読みません({clue})", strip(text)) }
}
