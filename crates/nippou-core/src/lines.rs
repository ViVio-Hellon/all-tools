//! ラインの呼び名
//!
//! 正しい呼び名は日報の定義の表(`tools/nippou/nippou/logic/line_names.py`)です。
//! 前の名前(VBA の `LS` など)は読み替えますが、**書き間違い(`l-1`・`中板 3`)は当てません。**

use crate::text::{digit, fold};

/// (正規の呼び名, 前の名前)。並びは日報の選ぶ欄と同じ
pub const LINES: [(&str, &str); 9] = [
    ("L-1", "L1"),
    ("LVC", "LVC"),
    ("HVC", "HVC"),
    ("機側", "LS"),
    ("NS1", "NS1"),
    ("AIM", "AIM"),
    ("トット", "TOT"),
    ("バランサー", "BALA"),
    (NUMBERED, "MARU"),
];

/// 番号とセットで書くライン(`中板3`)。ラインとしては番号を落とす
const NUMBERED: &str = "中板";

/// シートに書いてある呼び名 → 正規の呼び名。当たらなければ `None`。
///
/// 当たりを付けるだけです。入れる先のラインは、人が選んだものを優先してください。
pub fn guess(text: &str) -> Option<&'static str> {
    let text = fold(text);
    let name = match text.trim_end_matches(|ch| digit(ch).is_some()) {
        head if head == NUMBERED => head,
        _ => &text,
    };
    LINES
        .iter()
        .find(|(official, old)| *official == name || *old == text)
        .map(|(official, _)| *official)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 呼び名を当てる() {
        for (text, want) in [
            ("機側", Some("機側")),
            (" LS ", Some("機側")),
            ("ＬＳ", Some("機側")),
            ("L1", Some("L-1")),
            ("ﾄｯﾄ", Some("トット")),
            ("中板", Some("中板")),
            ("中板3", Some("中板")),
            ("中板９９", Some("中板")),
            ("MARU", Some("中板")),
            ("MARU3", None),
            ("中板 3", None),
            ("l-1", None),
            ("ls", None),
            ("HVC1", None),
            ("コイル", None),
            ("", None),
        ] {
            assert_eq!(guess(text), want, "{text}");
        }
    }
}
