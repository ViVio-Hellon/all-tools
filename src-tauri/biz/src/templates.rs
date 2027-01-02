//! 画面の型紙(Jinja2)を、Python が読んでいるのと同じファイルから、同じ HTML にする。
//!
//! 字の逃がし方・真偽や None の出し方・JSON の入れ方を Flask(Jinja2・markupsafe)に合わせる

use std::path::Path;

use minijinja::value::{Kwargs, ValueKind};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, Value};
use serde_json::Value as J;

use crate::pyjson::{ascii_only, dumps_sorted, py_str};

/// markupsafe の `escape`
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            c => out.push(c),
        }
    }
    out
}

/// Python の `html.escape`
pub fn html_escape(text: &str) -> String {
    escape(text).replace("&#39;", "&#x27;").replace("&#34;", "&quot;")
}

/// Python の `str(値)`
pub fn text_of(v: &Value) -> String {
    match v.kind() {
        ValueKind::Undefined => String::new(),
        ValueKind::String => v.as_str().unwrap_or("").into(),
        _ => serde_json::to_value(v).map_or_else(|_| v.to_string(), |j| py_str(&j)),
    }
}

/// Flask の `tojson`(`<` `>` `&` `'` を、画面のタグと混ざらない形に)
pub fn to_json(v: &J) -> String {
    let mut out = String::new();
    for c in dumps_sorted(v).chars() {
        match c {
            '<' | '>' | '&' | '\'' => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out
}

/// 部品の宛先(`url_for('static', …)`)
pub fn static_url(name: &str, version: &str) -> String {
    let quoted = quote(name, b"_.-~/!$&'()*+,;=:@");
    if version.is_empty() { format!("/static/{quoted}") } else { format!("/static/{quoted}?v={version}") }
}

pub fn quote(text: &str, keep: &[u8]) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || keep.contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Python の `str.format` と同じ読み方で、`{名前}` に値を入れる(`{{` `}}` は括弧そのもの)
pub fn fill(page: &str, values: &[(&str, String)]) -> String {
    let (mut out, mut rest) = (String::with_capacity(page.len()), page);
    while let Some(at) = rest.find(['{', '}']) {
        out += &rest[..at];
        let here = &rest[at..];
        rest = if here.starts_with("{{") || here.starts_with("}}") {
            out += &here[..1];
            &here[2..]
        } else if let Some((name, after)) = here[1..].split_once('}') {
            out += values.iter().find(|(k, _)| *k == name).map_or("", |(_, v)| v);
            after
        } else {
            ""
        };
    }
    out + rest
}

pub struct Pages {
    env: Environment<'static>,
}

impl Pages {
    /// `dir` の型紙を読む。`version` は部品の宛先に付ける版(付けないツールは空)
    pub fn new(dir: &Path, version: &str) -> Self {
        let mut env = Environment::new();
        env.set_loader(minijinja::path_loader(dir));
        env.set_auto_escape_callback(|name| if name.ends_with(".html") { AutoEscape::Html } else { AutoEscape::None });
        env.set_formatter(|out, state, v| {
            let text = text_of(v);
            let done = if v.is_safe() || matches!(state.auto_escape(), AutoEscape::None) { out.write_str(&text) } else { out.write_str(&escape(&text)) };
            done.map_err(Error::from)
        });
        env.add_filter("tojson", |v: Value| -> Result<Value, Error> {
            let v = serde_json::to_value(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
            Ok(Value::from_safe_string(to_json(&v)))
        });
        env.add_filter("urlencode", |v: Value| quote(&text_of(&v), b"_.-~/"));
        let version = version.to_string();
        env.add_function("url_for", move |endpoint: String, more: Kwargs| -> Result<String, Error> {
            if endpoint != "static" {
                return Err(Error::new(ErrorKind::InvalidOperation, format!("知らない宛先です: {endpoint}")));
            }
            Ok(static_url(&more.get::<String>("filename")?, &version))
        });
        env.set_unknown_method_callback(|_, v, method, args| match (method, v.kind()) {
            ("get", ValueKind::Map) => {
                let found = args.first().map_or(Value::UNDEFINED, |k| v.get_item(k).unwrap_or_default());
                Ok(if found.is_undefined() { args.get(1).cloned().unwrap_or_else(|| Value::from(())) } else { found })
            }
            ("as_dict", ValueKind::Map) => Ok(v.clone()),
            ("label", ValueKind::Map) => v.get_attr("label"),
            // 3桁ごとの区切り
            ("format", ValueKind::String) if v.as_str() == Some("{:,}") => {
                let digits = args.first().map_or_else(String::new, ToString::to_string);
                Ok(digits.char_indices().fold(String::new(), |mut out, (i, c)| {
                    if i > 0 && (digits.len() - i) % 3 == 0 && !out.ends_with('-') {
                        out.push(',');
                    }
                    out.push(c);
                    out
                }).into())
            }
            ("items", ValueKind::Map) => v.try_iter()?.map(|k| v.get_item(&k).map(|x| vec![k, x])).collect::<Result<Vec<_>, _>>().map(Value::from),
            _ => Err(Error::from(ErrorKind::UnknownMethod)),
        });
        Self { env }
    }

    /// `tojson` を `\uXXXX` で書く(Flask の既定のままのツール)
    pub fn ascii(mut self) -> Self {
        self.env.add_filter("tojson", |v: Value| -> Result<Value, Error> {
            let v = serde_json::to_value(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
            Ok(Value::from_safe_string(ascii_only(&to_json(&v))))
        });
        self
    }

    pub fn env(&mut self) -> &mut Environment<'static> {
        &mut self.env
    }

    /// 値(`J`)と、そのまま入れる HTML の一片(`safe`)で組み立てる
    pub fn render(&self, name: &str, values: &J, safe: &[(&'static str, String)]) -> Result<String, String> {
        let why = |e: Error| std::iter::successors(Some(&e as &dyn std::error::Error), |e| e.source()).map(|e| e.to_string()).collect::<Vec<_>>().join(" ← ");
        let mut all: std::collections::BTreeMap<String, Value> = values.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), Value::from_serialize(v))).collect();
        for (k, html) in safe {
            let html = Value::from_safe_string(html.clone());
            all.insert(k.to_string(), Value::from_function(move || html.clone()));
        }
        self.env.get_template(name).and_then(|t| t.render(all)).map_err(why)
    }
}
