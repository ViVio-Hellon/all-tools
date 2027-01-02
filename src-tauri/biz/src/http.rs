//! 画面の要求と答えの形(窓でもブラウザでも同じ)。ツールの Python(Flask)と同じ読み方をする

use percent_encoding::percent_decode_str;
use serde_json::{json, Map, Value as J};

use crate::pyjson::{dumps, jsonify, jsonify_ascii};
use crate::pyjson_read::{decode, loads};

#[derive(Debug, Clone, Default)]
pub struct Ask {
    pub method: String,
    /// 逃がした字を戻した道
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn plus(text: &str) -> String {
    percent_decode_str(&text.replace('+', " ")).decode_utf8_lossy().into_owned()
}

impl Ask {
    pub fn new(method: &str, path: &str, query: &str, headers: Vec<(String, String)>, body: &[u8]) -> Self {
        let query = query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (plus(k), plus(v))).collect();
        Self { method: method.to_ascii_uppercase(), path: percent_decode_str(path).decode_utf8_lossy().into_owned(), query, headers, body: body.into() }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn head(&self, name: &str) -> &str {
        self.header(name).unwrap_or("")
    }

    pub fn arg(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// 送られてきた JSON(`get_json(silent=True)`)。`force` なら種類を見ない
    pub fn json(&self, force: bool) -> Option<J> {
        let kind = self.head("content-type").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        let named = kind == "application/json" || (kind.starts_with("application/") && kind.ends_with("+json"));
        (force || named).then(|| loads(decode(&self.body).ok()?).ok()).flatten()
    }

    /// 画面の記入欄(`multipart/form-data`)
    pub fn form(&self) -> Vec<Part<'_>> {
        let kind = self.head("content-type");
        let Some((_, mark)) = kind.split_once("boundary=").filter(|_| kind.to_ascii_lowercase().starts_with("multipart/form-data")) else { return Vec::new() };
        let mark = format!("--{}", mark.split(';').next().unwrap_or("").trim().trim_matches('"'));
        let find = |from: usize, what: &[u8]| self.body[from..].windows(what.len()).position(|w| w == what).map(|i| from + i);
        let (mut out, next) = (Vec::new(), format!("\r\n{mark}"));
        let mut at = find(0, mark.as_bytes()).map(|i| i + mark.len());
        while let Some(from) = at.filter(|i| self.body[*i..].starts_with(b"\r\n")) {
            let (Some(head_end), Some(end)) = (find(from, b"\r\n\r\n"), find(from + 2, next.as_bytes())) else { break };
            let head = String::from_utf8_lossy(&self.body[from..head_end]).into_owned();
            let named = |key: &str| head.split_once(&format!("{key}=\"")).and_then(|(_, rest)| rest.split_once('"')).map_or_else(String::new, |(v, _)| v.to_string());
            out.push(Part { name: named("; name"), filename: named("; filename"), content: &self.body[(head_end + 4).min(end)..end] });
            at = Some(end + next.len());
        }
        out
    }

    /// 辞書でなければ空の辞書
    pub fn fields(&self) -> Map<String, J> {
        match self.json(false) {
            Some(J::Object(o)) => o,
            _ => Map::new(),
        }
    }
}

/// 記入欄の1つ。`filename` は、ファイルの欄だけ
pub struct Part<'a> {
    pub name: String,
    pub filename: String,
    pub content: &'a [u8],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn new(status: u16, mime: &str, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: vec![("Content-Type".into(), mime.into())], body: body.into() }
    }

    pub fn json(status: u16, v: &J) -> Self {
        Self::new(status, "application/json", jsonify(v))
    }

    /// 日本語を `\uXXXX` にして返すツール(カレンダー)
    pub fn json_ascii(status: u16, v: &J) -> Self {
        Self::new(status, "application/json", jsonify_ascii(v))
    }

    pub fn html(body: String) -> Self {
        Self::new(200, "text/html; charset=utf-8", body)
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name.into(), value.into()));
    }
}

/// 長さ・中身の違いで時間が変わらない比べ方
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

fn standard(status: u16, title: &str, text: &str) -> Answer {
    Answer::new(status, "text/html; charset=utf-8", format!("<!doctype html>\n<html lang=en>\n<title>{status} {title}</title>\n<h1>{title}</h1>\n<p>{text}</p>\n"))
}

/// 知らない道
pub fn not_found() -> Answer {
    standard(404, "Not Found", "The requested URL was not found on the server. If you entered the URL manually please check your spelling and try again.")
}

/// 知っている道の、使えない呼び方
pub fn not_allowed() -> Answer {
    standard(405, "Method Not Allowed", "The method is not allowed for the requested URL.")
}

/// 思わぬ失敗(理由は記録へ)
pub fn broken() -> Answer {
    standard(500, "Internal Server Error", "The server encountered an internal error and was unable to complete your request. Either the server is overloaded or there is an error in the application.")
}

pub fn too_large(limit_mb: usize) -> Answer {
    let v = json!({"error": {"code": "too_large", "message": format!("送ったものが大きすぎます(上限 {limit_mb}MB)。小さくしてから送ってください")}});
    Answer::new(413, "application/json; charset=utf-8", dumps(&v))
}

pub fn redirect(to: &str) -> Answer {
    let mut a = Answer::new(302, "text/html; charset=utf-8", format!(
        "<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n\
         <p>You should be redirected automatically to the target URL: <a href=\"{to}\">{to}</a>. If not, click the link.\n"));
    a.set("Location", to);
    a
}
