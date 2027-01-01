//! JSON の読み方を Python の `json.loads` と同じにする。**読めない理由の文まで同じ**(画面と記録に出るため)

use serde_json::{Map, Number, Value as J};

use crate::pynum::py_float;

type Read<T> = Result<T, String>;

/// 1段深く読む上限(Python も深すぎるものは断る)
const DEEPEST: usize = 900;

struct Text {
    all: Vec<char>,
}

fn wrong(all: &[char], what: &str, at: usize) -> String {
    let before = &all[..at.min(all.len())];
    let line = before.iter().filter(|c| **c == '\n').count() + 1;
    let column = match before.iter().rposition(|c| *c == '\n') {
        Some(i) => at - i,
        None => at + 1,
    };
    format!("{what}: line {line} column {column} (char {at})")
}

impl Text {
    fn bad<T>(&self, what: &str, at: usize) -> Read<T> {
        Err(wrong(&self.all, what, at))
    }

    fn at(&self, i: usize) -> Option<char> {
        self.all.get(i).copied()
    }

    fn blank(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }

    fn is(&self, i: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(n, c)| self.at(i + n) == Some(c))
    }

    fn value(&self, i: usize, depth: usize) -> Read<(J, usize)> {
        if depth > DEEPEST {
            return Err("maximum recursion depth exceeded while decoding a JSON value".into());
        }
        for (word, v) in [("null", J::Null), ("true", J::Bool(true)), ("false", J::Bool(false)), ("NaN", J::Null), ("Infinity", J::Null), ("-Infinity", J::Null)] {
            if self.is(i, word) {
                return Ok((v, i + word.len()));
            }
        }
        match self.at(i) {
            Some('"') => self.text(i + 1).map(|(s, i)| (J::String(s), i)),
            Some('{') => self.object(i + 1, depth),
            Some('[') => self.array(i + 1, depth),
            Some('-' | '0'..='9') => self.number(i),
            _ => self.bad("Expecting value", i),
        }
    }

    fn number(&self, start: usize) -> Read<(J, usize)> {
        let digits = |mut i: usize| {
            while self.at(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            i
        };
        let head = start + usize::from(self.at(start) == Some('-'));
        let mut i = match self.at(head) {
            Some('0') => head + 1,
            Some('1'..='9') => digits(head),
            _ => return self.bad("Expecting value", start),
        };
        let mut float = false;
        if self.at(i) == Some('.') && digits(i + 1) > i + 1 {
            (i, float) = (digits(i + 1), true);
        }
        if matches!(self.at(i), Some('e' | 'E')) {
            let from = i + 1 + usize::from(matches!(self.at(i + 1), Some('+' | '-')));
            if digits(from) > from {
                (i, float) = (digits(from), true);
            }
        }
        let text: String = self.all[start..i].iter().collect();
        let whole = if float { None } else { text.parse::<i64>().map(Number::from).or_else(|_| text.parse::<u64>().map(Number::from)).ok() };
        Ok((whole.or_else(|| Number::from_f64(py_float(&text)?)).map_or(J::Null, J::Number), i))
    }

    fn text(&self, start: usize) -> Read<(String, usize)> {
        let (mut out, mut i) = (String::new(), start);
        loop {
            match self.at(i) {
                None => return self.bad("Unterminated string starting at", start - 1),
                Some('"') => return Ok((out, i + 1)),
                Some('\\') => {
                    let plain = match self.at(i + 1) {
                        None => return self.bad("Unterminated string starting at", start - 1),
                        Some('u') => {
                            let (c, next) = self.coded(i)?;
                            out.push(c);
                            i = next;
                            continue;
                        }
                        Some(c @ ('"' | '\\' | '/')) => c,
                        Some('b') => '\u{8}',
                        Some('f') => '\u{c}',
                        Some('n') => '\n',
                        Some('r') => '\r',
                        Some('t') => '\t',
                        Some(_) => return self.bad("Invalid \\escape", i),
                    };
                    out.push(plain);
                    i += 2;
                }
                Some(c) if c < ' ' => return self.bad("Invalid control character at", i),
                Some(c) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
    }

    fn four(&self, i: usize) -> Option<u32> {
        let word: String = self.all.get(i..i + 4)?.iter().collect();
        word.chars().all(|c| c.is_ascii_hexdigit()).then(|| u32::from_str_radix(&word, 16).ok()).flatten()
    }

    /// `\uXXXX`(2つで1字のものも)。片方だけのものは、ファイルに書けない字なので置き換える
    fn coded(&self, at: usize) -> Read<(char, usize)> {
        let Some(first) = self.four(at + 2) else {
            return self.bad("Invalid \\uXXXX escape", at + 1);
        };
        if (0xd800..0xdc00).contains(&first) && self.is(at + 6, "\\u") {
            if let Some(second) = self.four(at + 8).filter(|n| (0xdc00..0xe000).contains(n)) {
                let whole = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                return Ok((char::from_u32(whole).unwrap_or('\u{fffd}'), at + 12));
            }
        }
        Ok((char::from_u32(first).unwrap_or('\u{fffd}'), at + 6))
    }

    fn array(&self, start: usize, depth: usize) -> Read<(J, usize)> {
        let (mut out, mut i) = (vec![], self.blank(start));
        if self.at(i) == Some(']') {
            return Ok((J::Array(out), i + 1));
        }
        loop {
            let (v, next) = self.value(i, depth + 1)?;
            out.push(v);
            i = self.blank(next);
            match self.at(i) {
                Some(']') => return Ok((J::Array(out), i + 1)),
                Some(',') => i = self.blank(i + 1),
                _ => return self.bad("Expecting ',' delimiter", i),
            }
        }
    }

    fn object(&self, start: usize, depth: usize) -> Read<(J, usize)> {
        let (mut out, mut i) = (Map::new(), self.blank(start));
        if self.at(i) == Some('}') {
            return Ok((J::Object(out), i + 1));
        }
        loop {
            if self.at(i) != Some('"') {
                return self.bad("Expecting property name enclosed in double quotes", i);
            }
            let (key, next) = self.text(i + 1)?;
            i = self.blank(next);
            if self.at(i) != Some(':') {
                return self.bad("Expecting ':' delimiter", i);
            }
            let (v, next) = self.value(self.blank(i + 1), depth + 1)?;
            out.insert(key, v);
            i = self.blank(next);
            match self.at(i) {
                Some('}') => return Ok((J::Object(out), i + 1)),
                Some(',') => i = self.blank(i + 1),
                _ => return self.bad("Expecting ',' delimiter", i),
            }
        }
    }
}

/// `json.loads(text)`。だめなら Python の `str(JSONDecodeError)`
pub fn loads(text: &str) -> Read<J> {
    let text = Text { all: text.chars().collect() };
    if text.at(0) == Some('\u{feff}') {
        return text.bad("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0);
    }
    let (v, end) = text.value(text.blank(0), 0)?;
    let end = text.blank(end);
    if end < text.all.len() {
        return text.bad("Extra data", end);
    }
    Ok(v)
}

/// UTF-8 の文字にする。だめなら Python の `str(UnicodeDecodeError)`
pub fn decode(bytes: &[u8]) -> Read<&str> {
    std::str::from_utf8(bytes).map_err(|e| {
        let at = e.valid_up_to();
        let (len, why) = match e.error_len() {
            None => (bytes.len() - at, "unexpected end of data"),
            Some(n) if n > 1 || matches!(bytes[at], 0xc2..=0xf4) => (n, "invalid continuation byte"),
            Some(n) => (n, "invalid start byte"),
        };
        if len > 1 {
            format!("'utf-8' codec can't decode bytes in position {at}-{}: {why}", at + len - 1)
        } else {
            format!("'utf-8' codec can't decode byte 0x{:02x} in position {at}: {why}", bytes[at])
        }
    })
}

/// 頭の印(BOM)を落とす(`utf-8-sig`)
pub fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}
