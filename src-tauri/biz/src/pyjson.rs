//! JSON を Python の `json.dumps(…, ensure_ascii=False)` と同じ文字にする。
//! 設定・記録のファイルを Python と Rust の両方が書く間、書き方で差が出ないようにするため

use serde_json::{Number, Value as J};

use crate::pynum::repr;

fn number(n: &Number) -> String {
    match (n.as_i64(), n.as_u64(), n.as_f64()) {
        (Some(i), _, _) => i.to_string(),
        (_, Some(u), _) => u.to_string(),
        (_, _, Some(f)) => repr(f),
        _ => n.to_string(),
    }
}

fn string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Style {
    indent: Option<usize>,
    sort: bool,
    /// 区切りの空白を入れない(Flask の応答)
    tight: bool,
}

fn write(v: &J, st: &Style, depth: usize, out: &mut String) {
    let line = |d: usize, out: &mut String| {
        if let Some(n) = st.indent {
            out.push('\n');
            out.push_str(&" ".repeat(n * d));
        }
    };
    let comma = if st.indent.is_some() || st.tight { "," } else { ", " };
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Number(n) => out.push_str(&number(n)),
        J::String(s) => string(s, out),
        J::Array(a) if a.is_empty() => out.push_str("[]"),
        J::Object(o) if o.is_empty() => out.push_str("{}"),
        J::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(comma);
                }
                line(depth + 1, out);
                write(x, st, depth + 1, out);
            }
            line(depth, out);
            out.push(']');
        }
        J::Object(o) => {
            let mut items: Vec<_> = o.iter().collect();
            if st.sort {
                items.sort_by_key(|(k, _)| k.as_str());
            }
            out.push('{');
            for (i, (k, x)) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(comma);
                }
                line(depth + 1, out);
                string(k, out);
                out.push_str(if st.tight { ":" } else { ": " });
                write(x, st, depth + 1, out);
            }
            line(depth, out);
            out.push('}');
        }
    }
}

fn dump(v: &J, st: Style) -> String {
    let mut out = String::new();
    write(v, &st, 0, &mut out);
    out
}

pub fn dumps(v: &J) -> String {
    dump(v, Style { indent: None, sort: false, tight: false })
}
pub fn dumps_sorted(v: &J) -> String {
    dump(v, Style { indent: None, sort: true, tight: false })
}
pub fn dumps_indent(v: &J, indent: usize) -> String {
    dump(v, Style { indent: Some(indent), sort: false, tight: false })
}

/// Flask の `jsonify` と同じ本文(鍵は字の順・空白なし・終わりに改行)
pub fn jsonify(v: &J) -> String {
    dump(v, Style { indent: None, sort: true, tight: true }) + "\n"
}

/// 日本語を `\uXXXX` に
pub fn ascii_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out += &format!("\\u{u:04x}"));
        }
    }
    out
}

/// Flask の `jsonify` の、日本語を `\uXXXX` で書くほう(Flask のふつうの設定のツール)
pub fn jsonify_ascii(v: &J) -> String {
    ascii_only(&jsonify(v))
}

/// Python の `str(値)`(JSON から読んだ値)
pub fn py_str(v: &J) -> String {
    match v {
        J::Null => "None".into(),
        J::Bool(b) => if *b { "True" } else { "False" }.into(),
        J::Number(n) => number(n),
        J::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// Python の真偽(空・0・None は偽)
pub fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64() != Some(0.0),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(o) => !o.is_empty(),
    }
}

/// `str(値 or "")`
pub fn text_or_empty(v: &J) -> String {
    if truthy(v) { py_str(v) } else { String::new() }
}

/// Python の `==`(`0` と `False`、`1` と `1.0` は同じ。中身も同じ決まりで、辞書の並びは見ない)
pub fn py_eq(a: &J, b: &J) -> bool {
    let number = |v: &J| match v {
        J::Bool(b) => Some(*b as i64 as f64),
        J::Number(n) => n.as_f64(),
        _ => None,
    };
    match (a, b) {
        (J::Number(x), J::Number(y)) if x.is_i64() && y.is_i64() => x == y,
        (J::Array(x), J::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| py_eq(x, y)),
        (J::Object(x), J::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w))),
        _ => a == b || matches!((number(a), number(b)), (Some(x), Some(y)) if x == y),
    }
}

/// Python の `repr(値)`(一覧・辞書の `str()` の中身も、この形)
pub fn py_repr(v: &J) -> String {
    match v {
        J::String(s) => repr_text(s),
        J::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        J::Object(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("{}: {}", repr_text(k), py_repr(v))).collect::<Vec<_>>().join(", ")),
        other => py_str(other),
    }
}

/// `str.isprintable()` が偽の字(割り当ての無い番号は見ない)
fn is_hidden(c: char) -> bool {
    matches!(c as u32, 0..=0x1f | 0x7f..=0xa0 | 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x1680 | 0x180e | 0x2000..=0x200f
        | 0x2028..=0x202f | 0x205f..=0x206f | 0x3000 | 0xe000..=0xf8ff | 0xfeff | 0xfff9..=0xfffb | 0xe0000..=0x10ffff)
}

fn repr_text(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\n' => out += "\\n",
            '\r' => out += "\\r",
            '\t' => out += "\\t",
            '\\' => out += "\\\\",
            c if c == quote => out.extend(['\\', c]),
            c if is_hidden(c) => out += &match c as u32 {
                n @ 0..=0xff => format!("\\x{n:02x}"),
                n @ 0x100..=0xffff => format!("\\u{n:04x}"),
                n => format!("\\U{n:08x}"),
            },
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}
