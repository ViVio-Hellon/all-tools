//! xlsx のセルを読む ── **ふりがな(`rPh`)は値に混ぜません**
//!
//! 流れは excel-layout-csv-converter の `src-tauri/core/src/xlsx_read.rs`(a682f29)を写したものです。
//! 違うところは3つです。
//!
//! - **数のセルを短い書き方に直す**([`short_number`])。日報と同じ
//! - ファイルの場所ではなく、中身(バイト列)を受け取る
//! - XML を切り分けるのは `quick-xml`。壊れた XML を途中まで読んで黙って続けない
//!
//! 値は字のまま返します(`17` は `"17"`)。日報の欄は字で持っているためです。

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use quick_xml::events::Event as Xml;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::NsReader;

use crate::text::{float, repr, strip};

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RELATION: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// xlsx として読めない。中身は人に見せる理由
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotXlsx(pub String);

impl std::fmt::Display for NotXlsx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotXlsx {}

/// シート1枚。`cells` は `{"A1": "値"}` で、**中身のあるセルだけ**
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sheet {
    pub name: String,
    pub cells: BTreeMap<String, String>,
}

impl Sheet {
    /// 1つのセル。無ければ空
    pub fn cell(&self, reference: &str) -> &str {
        self.cells.get(reference).map_or("", String::as_str)
    }

    /// 行ごとに畳む。`{12: {"D": "…"}}`
    pub fn rows(&self) -> BTreeMap<u32, BTreeMap<&str, &str>> {
        let mut rows: BTreeMap<u32, BTreeMap<&str, &str>> = BTreeMap::new();
        for (reference, text) in &self.cells {
            if let Some((column, number)) = split_ref(reference) {
                rows.entry(number).or_default().insert(column, text);
            }
        }
        rows
    }
}

/// `D12` → `("D", 12)`。読めなければ `None`
pub fn split_ref(reference: &str) -> Option<(&str, u32)> {
    let at = reference.find(|ch: char| !ch.is_ascii_uppercase())?;
    let (column, number) = reference.split_at(at);
    if column.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((column, number.parse().ok()?))
}

// ------------------------------------------------------------------
// XML
// ------------------------------------------------------------------
enum Event {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
    },
    End {
        name: String,
    },
    Text(String),
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> &'a str {
    attrs
        .iter()
        .find(|(one, _)| one == key)
        .map_or("", |(_, value)| value)
}

/// 札と字の並び。**表計算の名前空間でない札は、名前の頭に `?` を付けて**当たらないようにする
fn scan(raw: &[u8], part: &str) -> Result<Vec<Event>, NotXlsx> {
    scan_xml(raw).map_err(|reason| NotXlsx(format!("xlsx の中身を読めません({part}: {reason})")))
}

fn scan_xml(raw: &[u8]) -> Result<Vec<Event>, String> {
    let text =
        std::str::from_utf8(raw).map_err(|_| "文字コードが UTF-8 ではありません".to_string())?;
    let mut reader = NsReader::from_str(text.trim_start_matches('\u{feff}'));
    reader.config_mut().expand_empty_elements = true;
    let mut out: Vec<Event> = Vec::new();
    let mut depth = 0usize;
    let bad = |reason: &dyn std::fmt::Display| reason.to_string();
    // 1つの字が、`&amp;` などの所で切れて届くので、つなげる
    let push = |out: &mut Vec<Event>, more: &str| match out.last_mut() {
        Some(Event::Text(before)) => before.push_str(more),
        _ => out.push(Event::Text(more.to_string())),
    };
    loop {
        let (space, event) = reader.read_resolved_event().map_err(|e| bad(&e))?;
        let known =
            matches!(space, ResolveResult::Bound(Namespace(ns)) if ns == MAIN || ns == PACKAGE);
        let named = |local: &str| {
            if known {
                local.to_string()
            } else {
                format!("?{local}")
            }
        };
        match event {
            Xml::Start(tag) => {
                let mut attrs = Vec::new();
                for one in tag.attributes() {
                    let one = one.map_err(|e| bad(&e))?;
                    let (space, local) = reader.resolver().resolve_attribute(one.key);
                    let local = local.as_ref();
                    let key = match space {
                        ResolveResult::Unbound => local.to_string(),
                        ResolveResult::Bound(Namespace(ns)) if ns == RELATION => {
                            format!("r:{local}")
                        }
                        _ => format!("?{local}"),
                    };
                    let value = quick_xml::escape::unescape(&one.value).map_err(|e| bad(&e))?;
                    attrs.push((key, value.into_owned()));
                }
                depth += 1;
                out.push(Event::Start {
                    name: named(tag.local_name().as_ref()),
                    attrs,
                });
            }
            Xml::End(tag) => {
                depth = depth.saturating_sub(1);
                out.push(Event::End {
                    name: named(tag.local_name().as_ref()),
                });
            }
            Xml::Text(text) => push(&mut out, &one_newline(&text)),
            Xml::CData(text) => push(&mut out, &one_newline(&text)),
            Xml::GeneralRef(name) => match name.resolve_char_ref().map_err(|e| bad(&e))? {
                Some(ch) => push(&mut out, ch.encode_utf8(&mut [0; 4])),
                None => match quick_xml::escape::resolve_predefined_entity(&name) {
                    Some(found) => push(&mut out, found),
                    None => return Err(format!("知らない書き方です &{};", &*name)),
                },
            },
            Xml::Eof if depth > 0 => return Err("途中で終わっています".into()),
            Xml::Eof => return Ok(out),
            _ => {}
        }
    }
}

/// XML の決まりどおり、改行を `\n` に揃える
fn one_newline(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// 囲みの中の `<t>` の字をつなぐ。`rPh`(ふりがな)の下は読まない。戻りは (字, 囲みの終わり)
fn texts_of(events: &[Event], from: usize) -> (String, usize) {
    let (mut out, mut depth, mut ruby, mut in_text) = (String::new(), 0usize, 0usize, false);
    for (at, event) in events.iter().enumerate().skip(from) {
        match event {
            Event::Start { name, .. } => {
                depth += 1;
                match name.as_str() {
                    "rPh" => ruby += 1,
                    "t" => in_text = ruby == 0,
                    _ => {}
                }
            }
            Event::End { name } => {
                if depth == 0 {
                    return (out, at);
                }
                depth -= 1;
                match name.as_str() {
                    "rPh" => ruby -= 1,
                    "t" => in_text = false,
                    _ => {}
                }
            }
            Event::Text(text) if in_text => out.push_str(text),
            Event::Text(_) => {}
        }
    }
    (out, events.len())
}

/// 文字列の置き場(`xl/sharedStrings.xml`)
fn shared_strings(events: &[Event]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < events.len() {
        if matches!(&events[at], Event::Start { name, .. } if name == "si") {
            let (text, end) = texts_of(events, at + 1);
            out.push(text);
            at = end;
        }
        at += 1;
    }
    out
}

/// シート1枚のセル。前後の空白は落とし、空のセルは入れない
fn cells_of(events: &[Event], strings: &[String]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut at = 0;
    while at < events.len() {
        let (reference, kind) = match &events[at] {
            Event::Start { name, attrs } if name == "c" => (attr(attrs, "r"), attr(attrs, "t")),
            _ => {
                at += 1;
                continue;
            }
        };
        let (raw, end) = value_of(events, at + 1, if kind == "inlineStr" { "is" } else { "v" });
        at = end + 1;
        let value = match kind {
            // 共有文字列の番号
            "s" => strip(&raw)
                .parse::<usize>()
                .ok()
                .and_then(|at| strings.get(at).cloned())
                .unwrap_or_default(),
            // #REF! などのエラー値
            "e" => String::new(),
            "" | "n" => short_number(&raw),
            _ => raw,
        };
        let value = strip(&value);
        if !reference.is_empty() && !value.is_empty() {
            found.insert(reference.to_string(), value.to_string());
        }
    }
    found
}

/// `<c>` の中の、はじめの `<v>`(または `<is>`)の字。戻りは (字, `</c>` の場所)
fn value_of(events: &[Event], from: usize, wanted: &str) -> (String, usize) {
    let (mut found, mut depth, mut at) = (None, 0usize, from);
    while at < events.len() {
        match &events[at] {
            Event::Start { name, .. } if depth == 0 && name == wanted && found.is_none() => {
                if wanted == "is" {
                    let (text, end) = texts_of(events, at + 1);
                    found = Some(text);
                    at = end;
                } else {
                    found = Some(match events.get(at + 1) {
                        Some(Event::Text(text)) => text.clone(),
                        _ => String::new(),
                    });
                    depth += 1;
                }
            }
            Event::Start { .. } => depth += 1,
            Event::End { .. } if depth == 0 => break,
            Event::End { .. } => depth -= 1,
            Event::Text(_) => {}
        }
        at += 1;
    }
    (found.unwrap_or_default(), at)
}

/// 数のセルを、Excel が見せる形に近い短い書き方へ。**値は変わらない。**
///
/// xlsx には2進の小数が17桁で入っている(`250.04313999999999`)。
fn short_number(text: &str) -> String {
    if text.contains('.') && !text.contains(['e', 'E']) {
        if let Some(number) = float(text).filter(|number| number.is_finite()) {
            let short = repr(number);
            if short.chars().count() < text.chars().count() {
                return short;
            }
        }
    }
    text.to_string()
}

// ------------------------------------------------------------------
// ブック
// ------------------------------------------------------------------
type Book<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

/// 中の1つ。無ければ `None`、あるのに取り出せなければ理由
fn part(book: &mut Book, name: &str) -> Result<Option<Vec<u8>>, NotXlsx> {
    let bad = |reason: &dyn std::fmt::Display| {
        NotXlsx(format!("xlsx の中身を取り出せません({name}: {reason})"))
    };
    let mut file = match book.by_name(name) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(reason) => return Err(bad(&reason)),
    };
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(|reason| bad(&reason))?;
    Ok(Some(raw))
}

/// 無ければ断るもの。断り文は日報と同じ
fn needed(book: &mut Book, name: &str) -> Result<Vec<Event>, NotXlsx> {
    let raw = part(book, name)?.ok_or_else(|| {
        NotXlsx(format!(
            "xlsx の中身が足りません(\"There is no item named '{name}' in the archive\")"
        ))
    })?;
    scan(&raw, name)
}

/// ブックの中の全シートを、**ブックに並んでいる順**で返す。日報に使うのは1枚目だけ。
///
/// `sheet1.xml` と決め打ちにせず、関係ファイルから道をたどる(並べ替えたブックでは番号と順が合わない)。
pub fn read_sheets(raw: &[u8]) -> Result<Vec<Sheet>, NotXlsx> {
    let mut book = zip::ZipArchive::new(Cursor::new(raw))
        .map_err(|_| NotXlsx("xlsx ではありません(ZIPとして開けません)".into()))?;
    let strings = match part(&mut book, "xl/sharedStrings.xml")? {
        Some(raw) => shared_strings(&scan(&raw, "xl/sharedStrings.xml")?),
        None => Vec::new(),
    };
    let workbook = needed(&mut book, "xl/workbook.xml")?;
    let rels = needed(&mut book, "xl/_rels/workbook.xml.rels")?;

    let mut targets: BTreeMap<&str, &str> = BTreeMap::new();
    for event in &rels {
        if let Event::Start { name, attrs } = event {
            if name == "Relationship" {
                targets.insert(attr(attrs, "Id"), attr(attrs, "Target"));
            }
        }
    }
    let mut sheets = Vec::new();
    for event in &workbook {
        let Event::Start { name, attrs } = event else {
            continue;
        };
        if name != "sheet" {
            continue;
        }
        let target = targets.get(attr(attrs, "r:id")).copied().unwrap_or("");
        let path = if target.starts_with("xl/") {
            target.to_string()
        } else {
            format!("xl/{}", target.trim_start_matches('/'))
        };
        if let Some(raw) = part(&mut book, &path)? {
            sheets.push(Sheet {
                name: attr(attrs, "name").to_string(),
                cells: cells_of(&scan(&raw, &path)?, &strings),
            });
        }
    }
    if sheets.is_empty() {
        return Err(NotXlsx("シートが1枚もありません".into()));
    }
    Ok(sheets)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main""#;

    fn cells(body: &str, strings: &[&str]) -> BTreeMap<String, String> {
        let xml = format!("<worksheet {NS}><sheetData><row>{body}</row></sheetData></worksheet>");
        let strings: Vec<String> = strings.iter().map(|s| s.to_string()).collect();
        cells_of(&scan_xml(xml.as_bytes()).unwrap(), &strings)
    }

    #[test]
    fn ふりがなは値に混ぜない() {
        let xml = format!(
            r#"<sst {NS}><si><t>集計</t><rPh sb="0" eb="2"><t>シュウケイ</t></rPh></si>
               <si><r><t>前</t></r><r><t>後</t></r></si><si><t>a&amp;b&#x41;</t></si></sst>"#
        );
        assert_eq!(
            shared_strings(&scan_xml(xml.as_bytes()).unwrap()),
            ["集計", "前後", "a&bA"]
        );
    }

    #[test]
    fn セルの種類ごとに読む() {
        let found = cells(
            r#"<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>9</v></c>
               <c r="C1" t="inlineStr"><is><t> X </t></is></c><c r="D1"><f>1+1</f><v>9</v></c>
               <c r="E1" t="e"><v>#REF!</v></c><c r="F1"/><c r="G1"><v>1188.9000000000001</v></c>
               <c r="H1" t="str"><v>1188.9000000000001</v></c><c r="I1"><v>0.00001234</v></c>"#,
            &["集計"],
        );
        let found: Vec<(&str, &str)> = found
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("A1", "集計"),
                ("C1", "X"),
                ("D1", "9"),
                ("G1", "1188.9"),
                ("H1", "1188.9000000000001"),
                ("I1", "1.234e-05")
            ]
        );
    }

    #[test]
    fn 名前空間の頭が付いた書き方も読む() {
        let xml = r#"<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
            xmlns:y="urn:other"><x:c r="A1"><y:v>9</y:v><x:v>1</x:v></x:c><y:c r="B1"><y:v>2</y:v></y:c></x:worksheet>"#;
        let found = cells_of(&scan_xml(xml.as_bytes()).unwrap(), &[]);
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            [("A1".to_string(), "1".to_string())]
        );
    }

    #[test]
    fn 壊れたものは途中まで読まずに断る() {
        assert!(scan_xml(b"<a><b></b>").is_err());
        assert!(scan_xml(b"<a></b>").is_err());
        assert!(read_sheets(b"").is_err());
        assert!(read_sheets(b"PK\x03\x04").is_err());
    }

    #[test]
    fn セルの番地() {
        assert_eq!(split_ref("AA12"), Some(("AA", 12)));
        for bad in ["12", "A", "", "a1", "A1B"] {
            assert_eq!(split_ref(bad), None, "{bad}");
        }
    }
}
