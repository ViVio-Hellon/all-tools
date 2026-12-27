//! 字と数の読み書きを、いまの日報(Python)と同じにするための小さな部品
//!
//! 日報は「打った字」を数として読み、丸めて CSV へ書きます。Rust の標準の読み書きとは
//! 細かいところが違うので(全角の数字・最後の桁の丸め・足し算の誤差の直し方)、違うところだけを
//! ここに集めます。

use unicode_normalization::UnicodeNormalization;

/// ASCII のほかの「10進の数字」の 0。Python の `float()` は全角の「１２」も数として読む
const ZEROS: &[u32] = &[
    0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6,
    0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50,
    0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650,
    0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0,
    0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];

/// Python の `str.isspace` と同じ空白
pub(crate) fn is_space(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

/// Python の `str.strip()`
pub(crate) fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// 数字1つの値。全角なども読む
pub(crate) fn digit(ch: char) -> Option<u32> {
    if ch.is_ascii() {
        return ch.to_digit(10);
    }
    let code = ch as u32;
    let at = ZEROS.partition_point(|zero| *zero <= code);
    let value = code - ZEROS.get(at.checked_sub(1)?)?;
    (value < 10).then_some(value)
}

/// Python の `float(text)`。読めなければ `None`。
///
/// 前後の空白・符号・全角の数字・指数・数字の間の `_` を読み、`1,000` は読みません。
pub(crate) fn float(text: &str) -> Option<f64> {
    let plain: String = strip(text)
        .chars()
        .map(|ch| match digit(ch) {
            Some(value) => char::from_digit(value, 10).unwrap_or(ch),
            None => ch,
        })
        .collect();
    if !plain.contains('_') {
        return plain.parse().ok();
    }
    let chars: Vec<char> = plain.chars().collect();
    let between_digits = |at: usize| {
        at > 0
            && chars[at - 1].is_ascii_digit()
            && chars.get(at + 1).is_some_and(char::is_ascii_digit)
    };
    if (0..chars.len()).any(|at| chars[at] == '_' && !between_digits(at)) {
        return None;
    }
    plain.replace('_', "").parse().ok()
}

/// Python の `repr(float)`。**同じ値に戻る一番短い書き方**
pub(crate) fn repr(value: f64) -> String {
    let written = format!("{value:e}");
    let (digits, power) = written.split_once('e').unwrap_or((&written, "0"));
    let power: i32 = power.parse().unwrap_or(0);
    if (-4..16).contains(&power) {
        return format!("{value:?}");
    }
    let sign = if power < 0 { '-' } else { '+' };
    format!("{digits}e{sign}{:02}", power.abs())
}

/// 全角半角と前後の空白を揃える(Python の `unicodedata.normalize("NFKC", text).strip()`)
pub(crate) fn fold(text: &str) -> String {
    let folded: String = text.nfkc().collect();
    strip(&folded).to_string()
}

/// Python の `f"{value:g}"`(6けた)
pub(crate) fn general(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        return format!("{value}").to_lowercase();
    }
    let written = format!("{value:.5e}");
    let (digits, power) = written.split_once('e').unwrap_or((&written, "0"));
    let power: i32 = power.parse().unwrap_or(0);
    let trim = |text: &str| match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_string(),
        false => text.to_string(),
    };
    if (-4..6).contains(&power) {
        return trim(&format!("{value:.*}", (5 - power) as usize));
    }
    let sign = if power < 0 { '-' } else { '+' };
    format!("{}e{sign}{:02}", trim(digits), power.abs())
}

/// VBA の `Format(x, "0.00")` と同じ四捨五入(0 から遠い方へ)
pub(crate) fn fixed(value: f64, digits: usize) -> String {
    let factor = 10f64.powi(digits as i32);
    let scaled = value * factor;
    let rounded = if scaled >= 0.0 {
        (scaled + 0.5).floor()
    } else {
        (scaled - 0.5).ceil()
    };
    // -0 は 0 と書く
    format!("{:.digits$}", rounded / factor + 0.0)
}

/// Python 3.12 からの `sum()`。小数の足し算の誤差を最後に直すので、ただの足し算と最後の桁が違う
pub(crate) fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut lost) = (0.0f64, 0.0f64);
    for value in values {
        let next = total + value;
        lost += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    if lost != 0.0 && lost.is_finite() {
        total + lost
    } else {
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 数として読むもの() {
        for (text, want) in [
            ("12", 12.0),
            (" 1.5 ", 1.5),
            ("+3", 3.0),
            ("１２", 12.0),
            ("1_0", 10.0),
            ("1e3", 1000.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("\u{3000}7", 7.0),
        ] {
            assert_eq!(float(text), Some(want), "{text}");
        }
        for text in [
            "",
            " ",
            "1,000",
            "_1",
            "1_",
            "1__0",
            "12枚",
            "1 2",
            "0x10",
            "１．５",
            "--1",
            ".",
        ] {
            assert_eq!(float(text), None, "{text}");
        }
    }

    #[test]
    fn 一番短い書き方() {
        for (value, want) in [
            (250.04314, "250.04314"),
            (3.0, "3.0"),
            (0.00001234, "1.234e-05"),
            (0.0001234, "0.0001234"),
            (1e16, "1e+16"),
            (123456789012345680.0, "1.2345678901234568e+17"),
            (-0.0, "-0.0"),
        ] {
            assert_eq!(repr(value), want);
        }
    }
    #[test]
    fn 六けたの書き方() {
        for (value, want) in [
            (6.00001, "6.00001"),
            (1.0, "1"),
            (0.0, "0"),
            (1234567.0, "1.23457e+06"),
            (999999.5, "1e+06"),
            (123456.0, "123456"),
            (100000.0, "100000"),
            (0.00001, "1e-05"),
            (0.5, "0.5"),
        ] {
            assert_eq!(general(value), want);
        }
    }

    #[test]
    fn 四捨五入() {
        for (value, digits, want) in [
            (0.5, 0, "1"),
            (2.5, 0, "3"),
            (-0.3, 0, "0"),
            (-2.5, 0, "-3"),
            (0.125, 2, "0.13"),
            (1.005, 2, "1.00"),
            (3.0, 2, "3.00"),
            (97.91666666666666, 1, "97.9"),
        ] {
            assert_eq!(fixed(value, digits), want, "{value}");
        }
    }

    #[test]
    fn 足し算の誤差を直す() {
        assert_eq!(sum([0.1; 10]), 1.0);
        assert_ne!([0.1; 10].iter().sum::<f64>(), 1.0);
        assert_eq!(sum([]), 0.0);
    }
}
