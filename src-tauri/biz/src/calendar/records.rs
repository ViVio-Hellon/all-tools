//! 手元DB の休み・連絡を読む・マス目の文にする(元: `calendar_app/repository.py` のうち、印刷に要る分)

use std::collections::HashMap;

use chrono::NaiveDate;
use rusqlite::{params_from_iter, Connection};

use super::view_rights::{allows, Rights};
use crate::pynum::{py_int, strip, Value};
use crate::pytime::strptime;
use crate::sqlite_toolkit::{read_value, Row};

pub const DATE_KEY: &str = "%Y/%m/%d";
pub const REST: &str = "休み";
pub const OTHER: &str = "その他";
pub const UNREGISTERED: &str = "未登録";
/// 連絡を残した班が分からない(前の版の)行に出す札
const NO_GROUP: &str = "(班なし)";

/// 全部の行。文字が UTF-8 でなければ失敗(Python と同じ)
pub(crate) fn rows(conn: &Connection, sql: &str, params: &[&str]) -> rusqlite::Result<Vec<Row>> {
    let mut statement = conn.prepare(sql)?;
    let names: Vec<String> = statement.column_names().into_iter().map(String::from).collect();
    let mut found = statement.query(params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(row) = found.next()? {
        let mut cells = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let cell = read_value(row.get_ref(i)?, &|b| std::str::from_utf8(b).ok().map(String::from));
            cells.push((name.clone(), cell.ok_or(rusqlite::Error::InvalidColumnType(i, name.clone(), rusqlite::types::Type::Text))?));
        }
        out.push(Row(cells));
    }
    Ok(out)
}

/// 休み管理の1行
#[derive(Debug, Clone, Default)]
pub struct DayRecord {
    pub id: i64,
    pub kubun: String,
    pub naiyou: String,
    pub code: String,
    pub shift: String,
    /// 残業で繋ぐ人・早出で繋ぐ人
    pub overtime: String,
    pub early: String,
    pub group: String,
    pub line: String,
    /// 連絡を残した班。前の版の行は空
    pub writer_group: String,
    /// 登録を押した時刻。前の版の行は空
    pub registered_at: String,
}

/// 班員名簿の1人
#[derive(Debug, Clone, Default)]
pub struct Worker {
    pub code: String,
    pub group: String,
    pub name: String,
    pub line: String,
    pub reading: String,
}

impl Worker {
    /// 3交替に入らない(昼勤・日勤など)。直と繋ぎを聞かない
    pub fn is_day_shift(&self) -> bool {
        !["A", "B", "C", "D"].contains(&self.group.as_str())
    }
}

impl DayRecord {
    pub fn read(row: &Row) -> Self {
        // 後から足した列は、無い表でも読める(空のまま)
        let raw = |name: &str| row.get(name).text_or_empty();
        let trimmed = |name: &str| strip(&raw(name)).to_string();
        Self {
            id: if let Value::Int(id) = row.get("ID") { *id } else { 0 },
            kubun: raw("区分"), naiyou: raw("登録内容"), code: raw("識別コード"), shift: trimmed("直"), overtime: trimmed("残業者"),
            early: trimmed("早出者"), group: trimmed("班"), line: trimmed("ライン"), writer_group: trimmed("記入班"), registered_at: trimmed("登録日時"),
        }
    }

    pub fn is_rest(&self) -> bool {
        self.kubun == REST
    }

    /// 連絡の見出し「L-1 B班からの連絡」。書いた班が残っていない行は「連絡(班なし)」
    fn origin(&self) -> String {
        let line = if self.line.is_empty() { "(所属不明)" } else { &self.line };
        if self.writer_group.is_empty() { format!("{line} 連絡{NO_GROUP}") } else { format!("{line} {}班からの連絡", self.writer_group) }
    }

    /// 連絡を残した時刻(秒は落とす)
    fn when(&self) -> String {
        let text = strip(&self.registered_at);
        let forms = ["%Y/%m/%d %H:%M:%S", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y/%m/%d %H:%M"];
        match forms.iter().find_map(|f| strptime(text, f)) {
            Some(at) => at.format("%Y/%m/%d %H:%M").to_string(),
            None if text.is_empty() => "時刻の記録なし".into(),
            None => text.into(),
        }
    }

    pub fn origin_when(&self) -> String {
        format!("{}　{}", self.origin(), self.when())
    }

    /// 前の直の残業と、次の直の早出で繋ぐ人
    fn links(&self, colon: &str) -> Option<String> {
        let (prev, next) = shift_neighbours(&self.shift)?;
        let who = |t: &str| if t.is_empty() { UNREGISTERED.to_string() } else { t.to_string() };
        Some(format!("\n  {prev}直残業{colon}{}\n  {next}直早出{colon}{}", who(&self.overtime), who(&self.early)))
    }

    /// その登録をこの端末に見せるか
    pub fn shown(&self, my_line: &str, rights: &Rights) -> bool {
        allows(if self.kubun == REST { &rights.rest } else { &rights.comment }, &self.line, my_line)
    }
}

/// `start` から `end` までの登録を、日付の文字ごとに
pub fn month_records(conn: &Connection, start: NaiveDate, end: NaiveDate) -> rusqlite::Result<HashMap<String, Vec<DayRecord>>> {
    let key = |d: NaiveDate| d.format(DATE_KEY).to_string();
    let mut out: HashMap<String, Vec<DayRecord>> = HashMap::new();
    for row in rows(conn, "SELECT * FROM \"休み管理\" WHERE \"日付\" >= ? AND \"日付\" <= ? ORDER BY \"ID\"", &[&key(start), &key(end)])? {
        let day = match row.get("日付") {
            Value::Text(t) => t.clone(),
            _ => continue,
        };
        out.entry(day).or_default().push(DayRecord::read(&row));
    }
    Ok(out)
}

/// マス目に出す短い文。休みは1件1行、連絡は「ライン + 残した班」ごとに「コメント有」を1行
pub fn day_text(records: &[DayRecord], my_line: &str, rights: &Rights) -> String {
    let (mut lines, mut heads) = (Vec::new(), Vec::<String>::new());
    for rec in records.iter().filter(|r| r.shown(my_line, rights)) {
        let mut head = if rec.line.is_empty() { String::new() } else { format!("{}:", rec.line) };
        if rec.kubun == REST {
            if !rec.group.is_empty() {
                head += &format!("{}班:", rec.group);
            }
            lines.push(format!("{head}{} 休", rec.naiyou));
        } else if rec.kubun == OTHER {
            // 前の版の行は宛先の班しか無いので、「からの連絡」と読ませない
            head += &if rec.writer_group.is_empty() { NO_GROUP.to_string() } else { format!("{}班", rec.writer_group) };
            if !heads.contains(&head) {
                heads.push(head);
            }
        }
    }
    lines.extend(heads.into_iter().map(|h| format!("{h} コメント有")));
    lines.join("\n")
}

/// 直の番号から、前の直と次の直(1→3/2、2→1/3、3→2/1)
pub fn shift_neighbours(shift: &str) -> Option<(i64, i64)> {
    let n = py_int(shift)?;
    Some((if n > 1 { n - 1 } else { 3 }, if n < 3 { n + 1 } else { 1 }))
}

/// マスに乗せたときの文。休みの繋ぎと、連絡がどの班から・いつ
pub fn tooltip(records: &[&DayRecord]) -> String {
    let targets: Vec<_> = records.iter().filter(|r| r.is_rest() && !r.shift.is_empty()).collect();
    let mut blocks = Vec::new();
    for (i, rec) in targets.iter().enumerate() {
        let Some(links) = rec.links("　") else { continue };
        let line = if rec.line.is_empty() { String::new() } else { format!("{}:", rec.line) };
        let group = if rec.group.is_empty() { String::new() } else { format!("{}班:", rec.group) };
        let number = if targets.len() > 1 { format!("[{}] ", i + 1) } else { String::new() };
        blocks.push(format!("{number}{line}{group}{}{links}", rec.naiyou));
    }
    let comments: Vec<String> = records.iter().filter(|r| r.kubun == OTHER).map(|r| r.origin_when()).collect();
    if !comments.is_empty() {
        blocks.push(comments.join("\n"));
    }
    blocks.join(&format!("\n{}\n", "-".repeat(20)))
}

/// 内容閲覧の文
pub fn detail(records: &[DayRecord]) -> String {
    if records.is_empty() {
        return "登録はありません。".into();
    }
    let blocks: Vec<String> = records.iter().map(|rec| {
        if !rec.is_rest() {
            return format!("[連絡] {}\n  {}", rec.origin_when(), rec.naiyou);
        }
        let mut head = "[休み] ".to_string();
        if !rec.line.is_empty() {
            head += &format!("{} ", rec.line);
        }
        if !rec.group.is_empty() {
            head += &format!("{}班 ", rec.group);
        }
        head += &rec.naiyou;
        if !rec.shift.is_empty() {
            head += &format!(" ({}直)", rec.shift);
        }
        head + &rec.links(": ").unwrap_or_default()
    }).collect();
    blocks.join(&format!("\n{}\n", "-".repeat(30)))
}
