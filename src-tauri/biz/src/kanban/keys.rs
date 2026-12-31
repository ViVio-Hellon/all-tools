//! 管理番号のそろえ方(元: `kanban/keys.py`)。同じ看板が `1` `1.0` `'１'` と違う形で届くので、比べるときは必ずここを通す。
//! DB へ書く値の形は変えない

use std::collections::{HashMap, HashSet};

use crate::pynum::{digit, int_str, py_float, strip, Value};
use crate::pystr::nfkc;

/// 整数として書ける数か(`[+-]?\d+(?:\.0*)?`)
fn integral(text: &str) -> bool {
    let t = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (whole, rest) = t.split_once('.').unwrap_or((t, ""));
    !whole.is_empty() && whole.chars().all(|c| digit(c).is_some()) && rest.chars().all(|c| c == '0')
}

/// 比べるための形。整数として書ける数は整数の書き方、ほかは前後の空白を落とした文字
pub fn normalize(value: &Value) -> String {
    let text = match value {
        Value::Null => return String::new(),
        Value::Float(v) if v.is_finite() && v.fract() == 0.0 => int_str(*v).unwrap_or_default(),
        other => other.py_str(),
    };
    let text = nfkc(&text);
    let text = strip(&text);
    if integral(text) {
        // けた数が多すぎて数にできないものは、文字のまま比べる
        if let Some(n) = py_float(text).and_then(|v| int_str(v).ok()) {
            return n;
        }
    }
    text.into()
}

pub fn normalize_str(text: &str) -> String {
    normalize(&text.into())
}

/// 同じ管理番号か。数として等しければ同じ(`'1.50'` と `1.5`)
pub fn same(a: &Value, b: &Value) -> bool {
    let (left, right) = (normalize(a), normalize(b));
    left == right || matches!((py_float(&left), py_float(&right)), (Some(x), Some(y)) if x == y)
}

/// 共有から届いた番号を、手元の番号に結び付ける。1対1に決まるものだけを結び、決まらない番号は2つ目に入れる(推し量って混ぜない)
pub fn pair(incoming: &[String], local: &[String]) -> (Vec<(String, String)>, HashSet<String>) {
    let arrived: HashSet<&String> = incoming.iter().collect();
    let mine: HashSet<&String> = local.iter().collect();
    let mut left_in: Vec<(String, Vec<&String>)> = Vec::new();
    let mut seen = HashSet::new();
    for raw in incoming.iter().filter(|r| !mine.contains(r) && seen.insert(*r)) {
        let canon = normalize_str(raw);
        match left_in.iter_mut().find(|(c, _)| *c == canon) {
            Some((_, raws)) => raws.push(raw),
            None => left_in.push((canon, vec![raw])),
        }
    }
    let mut left_local: HashMap<String, Vec<&String>> = HashMap::new();
    for key in local.iter().filter(|k| !arrived.contains(k)) {
        left_local.entry(normalize_str(key)).or_default().push(key);
    }
    let (mut pairs, mut unclear) = (Vec::new(), HashSet::new());
    for (canon, raws) in left_in {
        match left_local.get(&canon).map(Vec::as_slice) {
            None => {}
            Some([one]) if raws.len() == 1 => pairs.push((raws[0].clone(), (*one).clone())),
            Some(_) => {
                unclear.insert(canon);
            }
        }
    }
    (pairs, unclear)
}
