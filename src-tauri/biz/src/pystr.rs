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

/// `difflib.SequenceMatcher` の、合っている字の数
fn matched(a: &[char], b: &[char]) -> usize {
    let (mut at, mut best) = ((0, 0), 0);
    for i in 0..a.len() {
        for j in 0..b.len() {
            let n = a[i..].iter().zip(&b[j..]).take_while(|(x, y)| x == y).count();
            if n > best {
                (at, best) = ((i, j), n);
            }
        }
    }
    if best == 0 { 0 } else { best + matched(&a[..at.0], &b[..at.1]) + matched(&a[at.0 + best..], &b[at.1 + best..]) }
}

/// `difflib.get_close_matches(word, among, n=1, cutoff)`(短い字だけ。200字からの間引きはしない)
pub fn close_match<'a>(word: &str, among: &[&'a str], cutoff: f64) -> Option<&'a str> {
    let word: Vec<char> = word.chars().collect();
    let score = |x: &str| {
        let x: Vec<char> = x.chars().collect();
        2.0 * matched(&x, &word) as f64 / (x.len() + word.len()).max(1) as f64
    };
    let found = among.iter().map(|x| (score(x), *x)).filter(|(s, _)| *s >= cutoff);
    found.max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(b.1))).map(|(_, x)| x)
}

/// Python の `html.escape`
pub fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}
