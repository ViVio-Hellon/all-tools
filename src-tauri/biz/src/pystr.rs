//! 文字の扱いを Python と同じにする(土1)。全角半角・大文字小文字・見えない字

use unicode_normalization::UnicodeNormalization;

use crate::fold_table::FOLDS;
use crate::pynum::{is_space, strip};

/// `unicodedata.normalize("NFKC", text)`
pub fn nfkc(text: &str) -> String {
    text.nfkc().collect()
}

/// `str.casefold()`
pub fn casefold(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match FOLDS.binary_search_by_key(&c, |(k, _)| *k) {
            Ok(i) => out.push_str(FOLDS[i].1),
            Err(_) => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// 比べるときの形: 全角半角・前後の空白・大文字小文字を揃える
pub fn fold(text: &str) -> String {
    casefold(strip(&nfkc(text)))
}

/// `" ".join(text.split())`
pub fn squeeze(text: &str) -> String {
    text.split(is_space).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 先頭の `n` 文字(字の数で数える)。短ければそのまま
pub fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}
